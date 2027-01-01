//! Draws the file browser and transfers.

pub(super) mod browser;
mod host_picker;
mod transfers;
mod tree;

use std::time::Instant;

use gpui_kit::{
    AnyElement, ClickEvent, Context, ElementId, InteractiveElement as _, IntoElement, Render,
    SharedString, StatefulInteractiveElement as _, Window, canvas,
    component::{
        Disableable as _, Icon, IconName,
        button::{Button, ButtonVariants as _},
        resizable::{h_resizable, resizable_panel, v_resizable},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::files::{FileEndpoint, TransferStatus};

use crate::{locale, theme::ThemeTokens};

use super::{FilesPane, endpoint_name};

const FILES_WORKBENCH_MIN_COLUMN_WIDTH: f32 = 200.;
const FILES_WORKBENCH_STACK_THRESHOLD: f32 = FILES_WORKBENCH_MIN_COLUMN_WIDTH * 2. + 20.;

impl Render for FilesPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_name_input(window, cx);
        self.ensure_host_search_input(super::FilePaneSide::Left, window, cx);
        self.ensure_host_search_input(super::FilePaneSide::Right, window, cx);
        self.permissions.ensure_input(window, cx);
        let visible_side = if self.compact_layout {
            1
        } else {
            self.active_side
        };
        let selected = self.panels[visible_side].selected.clone();
        self.permissions
            .sync_selection(selected.as_ref(), window, cx);
        self.initialize(cx);
        self.watch_transfer_queue(cx);
        let now = Instant::now();
        let data_entrance_applies = self.compact_layout && !self.file_workspace_layout;
        if !self.active || !data_entrance_applies || cx.reduce_motion() {
            self.data_entrance.settle();
        }
        if self.active
            && data_entrance_applies
            && !cx.reduce_motion()
            && self.data_entrance.is_running(now)
        {
            window.request_animation_frame();
        }
        let data_opacity = if data_entrance_applies {
            self.data_entrance.opacity(now)
        } else {
            1.0
        };
        let theme = ThemeTokens::current(window, cx);
        let theme = if self.compact_layout {
            theme.for_tool_panel()
        } else {
            theme
        };
        let empty_target = [0, 1].map(|side| {
            self.host_picker.enabled
                && self.host_picker.target_unselected[side]
                && !self.compact_layout
        });
        let browser_area = if self.compact_layout {
            if !self.compact_target_is_available() {
                render_compact_no_terminal_target(theme)
            } else {
                div()
                    .id("files-browser-area-compact")
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(browser::render_browser(
                        self,
                        1,
                        data_opacity,
                        window,
                        theme,
                        cx,
                    ))
                    .into_any_element()
            }
        } else if self.file_workspace_layout {
            div()
                .id("files-browser-area-workspace")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(browser::render_browser(self, 1, 1.0, window, theme, cx))
                .into_any_element()
        } else {
            let pane_id = cx.entity_id().as_u64();
            let orientation = window.use_keyed_state(
                format!("files-workbench-orientation-{pane_id}"),
                cx,
                |_, _| false,
            );
            let stacked = *orientation.read(cx);
            let measurement = canvas(
                move |bounds, _, app| {
                    let next = bounds.size.width < px(FILES_WORKBENCH_STACK_THRESHOLD);
                    if *orientation.read(app) != next {
                        app.defer(move |app| {
                            orientation.update(app, |stacked, cx| {
                                *stacked = next;
                                cx.notify();
                            });
                        });
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0();
            let split_id = format!(
                "files-workbench-split-{pane_id}-{}",
                if stacked { "vertical" } else { "horizontal" }
            );
            let minimum_extent = if stacked {
                px(160.)
            } else {
                px(FILES_WORKBENCH_MIN_COLUMN_WIDTH)
            };
            let left_side = if empty_target[0] {
                host_picker::render_empty_target(self, 0, theme, window, cx)
            } else {
                browser::render_browser(self, 0, 1.0, window, theme, cx).into_any_element()
            };
            let left_pane = resizable_panel()
                .size_range(minimum_extent..px(4_000.))
                .child(left_side);
            let right_side = if empty_target[1] {
                div()
                    .id("files-right-workbench")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(host_picker::render_empty_target(self, 1, theme, window, cx))
                    .into_any_element()
            } else {
                div()
                    .id("files-right-workbench")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(browser::render_browser(self, 1, 1.0, window, theme, cx))
                    .into_any_element()
            };
            let right_pane = resizable_panel()
                .size_range(minimum_extent..px(4_000.))
                .child(right_side);
            let split = if stacked {
                v_resizable(split_id).child(left_pane).child(right_pane)
            } else {
                h_resizable(split_id).child(left_pane).child(right_pane)
            };
            let area_padding = theme.metrics.gap / 2.;
            div()
                .id("files-browser-area-wide")
                .debug_selector(|| "files-browser-area-wide".to_owned())
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .flex()
                .px(area_padding)
                .py(area_padding)
                .relative()
                .overflow_hidden()
                .child(split)
                .child(measurement)
                .into_any_element()
        };
        let mut pane = div()
            .id("files-pane")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(if self.compact_layout {
                theme.tool_panel_surface
            } else {
                theme.materials.shell
            })
            .text_color(theme.foreground);
        let show_header = self.host_picker.enabled;
        if show_header {
            pane = pane.child(render_header(self, theme, cx));
        }
        pane = pane.child(browser_area);
        if should_render_transfers(self) {
            pane = pane.child(transfers::render_transfers(self, theme, cx));
        }
        if let Some(details) = render_status_details(self, theme) {
            pane = pane.child(details);
        }
        if let Some(status) = render_status(self, theme, cx) {
            pane = pane.child(status);
        }
        pane
    }
}

fn should_render_transfers(pane: &FilesPane) -> bool {
    if pane.file_workspace_layout {
        return false;
    }
    if !pane.compact_layout {
        return true;
    }
    if !pane.compact_target_is_available() {
        return false;
    }
    if matches!(pane.panels[1].endpoint, FileEndpoint::Local { .. }) {
        return !pane.transfer_rows.is_empty()
            || pane.queue.recovery_list_error.is_some()
            || pane
                .queue
                .is_clearing_for_origin(pane.transfer_origin.as_ref())
            || pane
                .transfer_recovery_rows
                .iter()
                .any(transfers::recovery_needs_attention);
    }
    true
}

fn render_header(
    pane: &mut FilesPane,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> impl IntoElement {
    let workbench = pane.host_picker.enabled;
    let title = if workbench {
        locale::text("Transfers")
    } else {
        locale::text("Files")
    };
    let pair_label = endpoint_pair_label(pane);
    let pair_tooltip = pair_label.clone();
    let mut header = crate::ui_surface::panel_header(theme)
        .w_full()
        .h(theme.metrics.control_height)
        .py_0()
        .bg(theme.materials.chrome)
        .child(
            div()
                .flex_shrink_0()
                .text_color(theme.accent)
                .text_size(theme.text_sm)
                .child(if workbench {
                    Icon::new(gpui_kit::assets::IconName::ArrowLeftRight)
                } else {
                    Icon::new(gpui_kit::assets::IconName::FolderOpen)
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(theme.text_sm)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .id("files-workbench-endpoint-pair")
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .tooltip(move |window, cx| Tooltip::new(pair_tooltip.clone()).build(window, cx))
                .child(pair_label),
        );
    if workbench {
        let refreshing = pane.panels.iter().any(|panel| panel.loading)
            || (pane.queue.recovery_list_loading && pane.queue.recovery_list_error.is_some());
        header = header.child(
            icon_button(
                "files-workbench-refresh",
                IconName::RefreshCw,
                locale::text("Refresh files and transfers"),
                refreshing,
            )
            .loading(refreshing)
            .loading_icon(IconName::RefreshCw)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.refresh_workbench(cx))),
        );
    }
    header
}

fn render_compact_no_terminal_target(theme: ThemeTokens) -> AnyElement {
    div()
        .id("files-no-current-terminal-target")
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(crate::ui_surface::panel_empty_state(
            theme,
            gpui_kit::assets::IconName::FolderOpen,
            locale::text("The current terminal has no available file target"),
            Some(locale::text(
                "Focus a ready local or SSH terminal to browse its files.",
            )),
        ))
        .into_any_element()
}

fn operation_status_visual(
    status: &str,
    has_directory_error: bool,
    theme: ThemeTokens,
) -> (IconName, gpui_kit::Hsla) {
    if has_directory_error {
        return (IconName::CircleAlert, theme.error);
    }
    let is_warning_or_progress = [
        "ancelled",
        "canceled",
        "in progress",
        "Deleting",
        "onfirming",
        "Partial",
        "nulowan",
        "w toku",
        "Usuwanie",
        "otwierdzanie",
        "zęściowo",
    ]
    .iter()
    .any(|word| status.contains(word));
    if is_warning_or_progress {
        (IconName::CircleAlert, theme.warning)
    } else {
        (IconName::CircleAlert, theme.error)
    }
}

fn render_status(
    pane: &FilesPane,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> Option<AnyElement> {
    let status = pane.visible_operation_status()?.to_owned();
    let side = if pane.compact_layout {
        1
    } else {
        pane.active_side
    };
    let directory_retry = if pane.directory_error_is_inline() {
        None
    } else {
        pane.panels[side].directory_error.clone()
    };
    let (status_icon, status_color) =
        operation_status_visual(&status, directory_retry.is_some(), theme);
    let status_tooltip = status.clone();
    let show_details = pane.visible_operation_status().is_some_and(|status| {
        pane.status_details_expanded
            || status.len() > 36
            || status.contains('\n')
            || locale::has_text(status, &["Not queued", "Failed items"])
    });
    let expanded = pane.status_details_expanded;
    let details_button = show_details.then(|| {
        Button::new("files-status-details")
            .compact()
            .ghost()
            .icon(if expanded {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            })
            .label(if expanded {
                locale::text("Hide")
            } else {
                locale::text("Details")
            })
            .accessibility_label(if expanded {
                locale::text("Hide full operation details")
            } else {
                locale::text("Show full operation details")
            })
            .tab_stop(true)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.status_details_expanded = !pane.status_details_expanded;
                cx.notify();
            }))
    });
    Some(
        div()
            .w_full()
            .min_h(theme.metrics.row_height)
            .flex_shrink_0()
            .px(theme.metrics.panel_padding)
            .py(theme.metrics.gap / 2.)
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_size(theme.text_xs)
            .text_color(status_color)
            .child(div().flex_shrink_0().child(status_icon))
            .child(
                div()
                    .id("files-operation-status-summary")
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .tooltip(move |window, cx| {
                        Tooltip::new(status_tooltip.clone()).build(window, cx)
                    })
                    .child(crate::locale::text(status)),
            )
            .children(details_button)
            .children(directory_retry.map(|error| {
                Button::new("files-retry-directory")
                    .compact()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .label(locale::text("Retry"))
                    .accessibility_label(locale::text("Retry current directory"))
                    .tooltip(error)
                    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        pane.retry_panel_load(side, cx);
                    }))
            }))
            .children(pane.status.as_ref().map(|_| {
                Button::new("files-dismiss-status")
                    .compact()
                    .ghost()
                    .icon(IconName::Close)
                    .accessibility_label(locale::text("Dismiss operation message"))
                    .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.status = None;
                        pane.status_details_expanded = false;
                        cx.notify();
                    }))
            }))
            .into_any_element(),
    )
}

fn render_status_details(pane: &FilesPane, theme: ThemeTokens) -> Option<AnyElement> {
    if !pane.status_details_expanded {
        return None;
    }
    let status = pane.visible_operation_status()?;
    Some(
        div()
            .id("files-status-details-panel")
            .w_full()
            .max_h(px(144.))
            .px(theme.metrics.panel_padding)
            .py(theme.metrics.gap)
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.materials.panel)
            .text_size(theme.text_sm)
            .text_color(theme.foreground)
            .role(gpui_kit::Role::Region)
            .aria_label(locale::text("Full operation result"))
            .child(crate::locale::text(status.to_owned()))
            .into_any_element(),
    )
}

pub(super) fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: SharedString,
    disabled: bool,
) -> Button {
    icon_button_without_tooltip(id, icon, label.clone(), disabled).tooltip(label)
}

pub(super) fn icon_button_without_tooltip(
    id: impl Into<ElementId>,
    icon: IconName,
    label: SharedString,
    disabled: bool,
) -> Button {
    crate::ui_button::icon_button(id, icon, label).disabled(disabled)
}

fn asset_icon_button(
    id: impl Into<ElementId>,
    icon: gpui_kit::assets::IconName,
    label: SharedString,
    disabled: bool,
) -> Button {
    crate::ui_button::icon_button(id, icon, label.clone())
        .disabled(disabled)
        .tooltip(label)
}

fn endpoint_pair_label(pane: &FilesPane) -> String {
    format!(
        "{} ↔ {}",
        side_endpoint_label(pane, 0),
        side_endpoint_label(pane, 1)
    )
}

fn side_endpoint_label(pane: &FilesPane, side: usize) -> String {
    if pane.host_picker.enabled && pane.host_picker.target_unselected[side] {
        return locale::text("Not selected").to_string();
    }
    let endpoint = &pane.panels[side].endpoint;
    match endpoint {
        FileEndpoint::Local { .. } => locale::text("This device").to_string(),
        FileEndpoint::Remote { host_id, .. } => pane
            .host_picker
            .hosts
            .iter()
            .find(|host| &host.id == host_id)
            .map(|host| host.name.clone())
            .unwrap_or_else(|| pane.target_names.display(endpoint).compact),
        FileEndpoint::Container { .. } => pane.target_names.display(endpoint).compact,
    }
}

fn transfer_status(status: TransferStatus) -> gpui_kit::SharedString {
    match status {
        TransferStatus::Queued => locale::text("Queued"),
        TransferStatus::Connecting => locale::text("Connecting"),
        TransferStatus::Transferring => locale::text("Transferring"),
        TransferStatus::WaitingForRecovery => locale::text("Waiting to recover"),
        TransferStatus::Committing => locale::text("Committing"),
        TransferStatus::Cancelling => locale::text("Cancelling"),
        TransferStatus::Succeeded => locale::text("Completed"),
        TransferStatus::Unchanged => locale::text("No changes"),
        TransferStatus::Skipped => locale::text("Skipped"),
        TransferStatus::Failed => locale::text("Failed"),
        TransferStatus::Cancelled => locale::text("Cancelled"),
    }
}

fn format_size(size: Option<u64>) -> String {
    match size {
        Some(bytes) if bytes >= 1024 * 1024 => {
            format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
        }
        Some(bytes) if bytes >= 1024 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        Some(bytes) => format!("{bytes} B"),
        None => String::new(),
    }
}
