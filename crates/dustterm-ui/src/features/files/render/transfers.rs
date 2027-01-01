//! Recent transfers and recovery details, shared by the file panel and the transfer view.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, SharedString,
    StatefulInteractiveElement as _,
    component::{
        Disableable as _, IconName,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, relative,
};
use dustterm_domain::files::{
    TransferFailureKind, TransferKind, TransferPhase, TransferSkipReason, TransferSkippedEntry,
    TransferStatus, TransferSummary,
};
use dustterm_domain::identity::TransferId;

use crate::{locale, theme::ThemeTokens};

use super::{format_size, icon_button, transfer_status};
use crate::features::files::FilesPane;
use crate::features::files::transfer_queue::is_clearable_history;

pub(super) fn render_transfers(
    pane: &mut FilesPane,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let compact_layout = pane.compact_layout;
    let projection =
        project_transfer_queue(&pane.transfer_rows, pane.queue.history_expanded, |id| {
            pane.transfers.is_drag_staging_pending_delivery(id)
        });
    let hidden_attention =
        hidden_attention_count(&pane.transfer_rows, &pane.transfer_recovery_rows, |id| {
            pane.transfers.is_drag_staging_pending_delivery(id)
        });
    let has_clearable_recovery =
        orphan_recovery_records(&pane.transfer_recovery_rows, &pane.transfer_rows)
            .iter()
            .any(|record| record.can_dismiss_without_live_task());
    let recovery_rows = if pane.queue.history_expanded {
        pane.transfer_recovery_rows
            .iter()
            .filter(|record| recovery_needs_attention(record))
            .cloned()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let rows = projection.visible_rows;
    let recovery_by_id = recovery_rows
        .iter()
        .map(|record| (record.id.clone(), record))
        .collect::<BTreeMap<_, _>>();
    let clearing_history = pane
        .queue
        .is_clearing_for_origin(pane.transfer_origin.as_ref());
    let has_scope_selector = pane.has_transfer_scope_selector();
    let action_btn_size = theme.metrics.icon_size + theme.metrics.gap;
    let detail_indent = theme.metrics.icon_size + theme.metrics.gap;
    let empty_queue = pane.queue.recovery_list_error.is_none()
        && pane.transfer_rows.is_empty()
        && !pane
            .transfer_recovery_rows
            .iter()
            .any(recovery_needs_attention)
        && projection.active_or_attention_count == 0
        && projection.clearable_history_count == 0;
    let list_scroll = pane.queue.list_scroll.clone();
    let mut list = div()
        .id("files-transfer-list")
        .debug_selector(|| "rr-files-transfer-list".into())
        .w_full()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .track_scroll(&list_scroll);
    let title = locale::text("Transfers");
    let queue_counts = transfer_queue_count_label(&pane.transfer_rows);
    let recovery_attention = pane
        .transfer_recovery_rows
        .iter()
        .any(recovery_needs_attention);
    let meta = |label: SharedString, tone: gpui_kit::Hsla| {
        let tooltip = label.clone();
        div()
            .id("files-transfer-queue-meta")
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .font_weight(gpui_kit::FontWeight::NORMAL)
            .text_color(tone)
            .when(!has_scope_selector, |el| el.text_right())
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .child(label)
    };
    let mut history_content = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(theme.metrics.gap)
        .text_size(theme.text_xs)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD);
    if !empty_queue {
        history_content =
            history_content.child(div().flex_shrink_0().text_color(theme.accent).child(
                if pane.queue.history_expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
            ));
    }
    history_content = history_content.child(div().flex_shrink_0().child(title));
    history_content = if empty_queue {
        history_content.child(meta(locale::text("No tasks"), theme.muted))
    } else if !pane.queue.history_expanded && pane.queue.recovery_list_error.is_some() {
        history_content.child(meta(locale::text("Recovery list failed"), theme.warning))
    } else if !pane.queue.history_expanded && hidden_attention > 0 {
        history_content.child(meta(
            locale::text(format!("{hidden_attention} active or needs attention")),
            theme.warning,
        ))
    } else if !pane.transfer_rows.is_empty() {
        history_content.child(meta(queue_counts, theme.muted))
    } else if recovery_attention {
        history_content.child(meta(locale::text("Recovery pending"), theme.warning))
    } else {
        history_content.child(div().flex_1())
    };
    let history_control: AnyElement = if empty_queue {
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .items_center()
            .child(history_content)
            .into_any_element()
    } else {
        Button::new("files-transfer-history")
            .compact()
            .ghost()
            .px_0()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .debug_selector(|| "rr-files-transfer-history".into())
            .accessibility_label(if pane.queue.history_expanded {
                locale::text("Collapse transfers")
            } else {
                locale::text("Expand transfers")
            })
            .child(history_content)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.toggle_transfer_history(cx)))
            .into_any_element()
    };
    let expanded_with_content = pane.queue.history_expanded && !empty_queue;
    let mut header = div()
        .id("files-transfer-queue-header")
        .w_full()
        .h(theme.metrics.row_height)
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .gap(theme.metrics.gap)
        .flex()
        .items_center()
        .when(expanded_with_content, |header| {
            header.border_b_1().border_color(theme.border)
        })
        .child(history_control);
    if has_scope_selector {
        let all = matches!(
            pane.transfer_query_scope,
            dustterm_application::transfers::TransferQueryScope::All
        );
        header = header.child(
            crate::ui_surface::segmented_tab_bar(theme)
                .id("files-transfer-scope-tabs")
                .child(render_transfer_scope_button(
                    "files-transfer-scope-all",
                    locale::text("All"),
                    locale::text("Show transfers from all sources"),
                    all,
                    theme,
                    cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.set_transfer_query_scope(
                            dustterm_application::transfers::TransferQueryScope::All,
                            cx,
                        );
                    }),
                ))
                .child(render_transfer_scope_button(
                    "files-transfer-scope-current",
                    locale::text("Current source"),
                    locale::text("Show transfers from this transfer workbench"),
                    !all,
                    theme,
                    cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.set_transfer_query_scope(pane.current_source_scope.clone(), cx);
                    }),
                )),
        );
    }
    if clearing_history {
        header = header.child(
            Button::new("files-transfer-clear-completed-cancel")
                .compact()
                .ghost()
                .size(action_btn_size)
                .flex_shrink_0()
                .icon(IconName::Close)
                .tooltip(locale::text("Clearing; click to cancel"))
                .accessibility_label(locale::text("Cancel cleanup"))
                .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                    pane.cancel_completed_transfer_history(cx)
                })),
        );
    } else if !matches!(
        pane.transfer_query_scope,
        dustterm_application::transfers::TransferQueryScope::All
    ) && !pane.transfer_rows_stale_for_scope
        && (projection.clearable_history_count > 0 || has_clearable_recovery)
    {
        let clear_label = locale::text("Clear finished transfers (keeps paused and pending items)");
        header = header.child(
            Button::new("files-transfer-clear-completed")
                .compact()
                .ghost()
                .size(action_btn_size)
                .flex_shrink_0()
                .debug_selector(|| "rr-files-transfer-clear".into())
                .icon(gpui_kit::assets::IconName::Trash)
                .tooltip(clear_label.clone())
                .accessibility_label(clear_label)
                .disabled(
                    pane.queue.has_pending_retry()
                        || pane.queue.has_pending_discard()
                        || pane.queue.is_clearing_history(),
                )
                .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                    pane.clear_completed_transfer_history(cx)
                })),
        );
    }
    let mut rendered_item_count = 0usize;
    if let Some(error) = &pane.queue.recovery_list_error {
        let message = locale::text(format!("Recovery list could not be read: {error}"));
        let retry_button = Button::new("files-transfer-recovery-list-retry")
            .compact()
            .ghost()
            .flex_shrink_0()
            .label(locale::text("Retry recovery list"))
            .icon(IconName::RefreshCw)
            .loading(pane.queue.recovery_list_loading)
            .loading_icon(IconName::RefreshCw)
            .disabled(pane.queue.recovery_list_loading)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.reload_transfers(cx)));
        let error_row = if compact_layout {
            div()
                .id("files-transfer-recovery-list-error")
                .w_full()
                .px(theme.metrics.panel_padding)
                .py(theme.metrics.gap)
                .flex()
                .flex_col()
                .items_start()
                .gap(theme.metrics.gap)
                .text_size(theme.text_xs)
                .child(div().w_full().text_color(theme.warning).child(crate::locale::text(message)))
                .child(retry_button)
        } else {
            let tooltip_message = message.clone();
            div()
                .id("files-transfer-recovery-list-error")
                .w_full()
                .px(theme.metrics.panel_padding)
                .py(theme.metrics.gap)
                .flex()
                .items_center()
                .gap(theme.metrics.gap)
                .text_size(theme.text_xs)
                .child(
                    div()
                        .id("files-transfer-recovery-list-error-message")
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_color(theme.warning)
                        .tooltip(move |window, cx| {
                            Tooltip::new(tooltip_message.clone()).build(window, cx)
                        })
                        .child(crate::locale::text(message)),
                )
                .child(retry_button)
        };
        rendered_item_count += 1;
        list = list.child(error_row);
    }

    for summary in rows {
        let id = summary.id.clone();
        let retry_id = id.clone();
        let discard_id = id.clone();
        let locate_id = id.clone();
        let recovery = recovery_by_id.get(&id).copied();
        let drag_staging = pane.transfers.is_drag_staging(&id);
        let direction = if drag_staging {
            locale::text("Prepare drag")
        } else {
            match (&summary.request.source, &summary.request.destination) {
                (dustterm_domain::files::FileEndpoint::Local { .. }, destination)
                    if !matches!(
                        destination,
                        dustterm_domain::files::FileEndpoint::Local { .. }
                    ) =>
                {
                    locale::text("Upload")
                }
                (source, dustterm_domain::files::FileEndpoint::Local { .. })
                    if !matches!(source, dustterm_domain::files::FileEndpoint::Local { .. }) =>
                {
                    locale::text("Download")
                }
                _ => locale::text("Copy"),
            }
        };
        let commit_unknown = summary.failure_kind == Some(TransferFailureKind::CommitUnknown)
            || recovery.is_some_and(|recovery| recovery.commit_unknown);
        let status =
            transfer_status_phase_label(direction.as_ref(), summary, drag_staging, commit_unknown);
        let safe_error = summary.safe_error.clone().unwrap_or_default();
        let source_name = super::endpoint_name(&summary.request.source)
            .unwrap_or_else(|| locale::text("File").to_string());
        let source_detail = pane.target_names.endpoint_detail(&summary.request.source);
        let destination = summary
            .actual_destination
            .as_ref()
            .unwrap_or(&summary.request.destination);
        let destination_name = super::endpoint_name(destination)
            .unwrap_or_else(|| locale::text("Destination").to_string());
        let show_destination_name = destination_name != source_name;
        let destination_tooltip = pane.target_names.endpoint_detail(destination);
        let source_tooltip = if drag_staging {
            source_detail
        } else {
            format!("{source_detail} → {destination_tooltip}")
        };
        let destination_location_tooltip = destination_tooltip.clone();
        let destination_for_location = destination.clone();
        let progress = summary
            .total_bytes
            .map(|total| {
                format!(
                    "{} / {}",
                    format_size(Some(summary.bytes_transferred)),
                    format_size(Some(total))
                )
            })
            .unwrap_or_else(|| format_size(Some(summary.bytes_transferred)));
        let percent = transfer_percent(summary);
        let paused = is_paused(summary);
        let show_progress_bar = (!is_terminal(summary.status) || paused) && percent.is_some();
        let compact_terminal_row = matches!(
            summary.status,
            TransferStatus::Succeeded
                | TransferStatus::Unchanged
                | TransferStatus::Skipped
                | TransferStatus::Cancelled
        ) && !paused
            && !summary.cleanup_pending
            && !summary.partial_commit
            && safe_error.is_empty()
            && summary.skipped.count() == 0
            && !commit_unknown;
        let has_top_border = rendered_item_count > 0;
        rendered_item_count += 1;
        let transfer_selector = format!("rr-files-transfer-{}", summary.id);
        let mut item = div()
            .id(format!("files-transfer-{}", summary.id))
            .debug_selector(move || transfer_selector.clone())
            .w_full()
            .px(theme.metrics.panel_padding)
            .py(if compact_terminal_row {
                theme.metrics.gap / 2.
            } else {
                theme.metrics.gap
            })
            .flex()
            .flex_col()
            .gap(theme.metrics.gap / 2.)
            .when(has_top_border, |row| {
                row.border_t_1().border_color(theme.border)
            });
        let status_icon = match summary.status {
            TransferStatus::Cancelled if paused => IconName::Pause,
            TransferStatus::Succeeded if summary.skipped.count() > 0 => IconName::CircleAlert,
            TransferStatus::Succeeded | TransferStatus::Unchanged | TransferStatus::Skipped => {
                IconName::CircleCheck
            }
            TransferStatus::Failed | TransferStatus::Cancelled => IconName::CircleAlert,
            _ => IconName::LoaderCircle,
        };
        let status_tone = if summary.cleanup_pending
            || (summary.status == TransferStatus::Succeeded && summary.skipped.count() > 0)
        {
            theme.warning
        } else {
            match summary.status {
                TransferStatus::Cancelled if paused => theme.muted,
                TransferStatus::Succeeded | TransferStatus::Unchanged | TransferStatus::Skipped => {
                    theme.success
                }
                TransferStatus::Failed | TransferStatus::Cancelled => theme.error,
                _ => theme.accent,
            }
        };
        let mut title = div()
            .w_full()
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .text_size(theme.text_xs)
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(status_tone)
                    .child(status_icon),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .overflow_hidden()
                    .text_color(theme.foreground)
                    .child(
                        div()
                            .id(format!("files-transfer-source-{}", summary.id))
                            .min_w(px(0.))
                            .flex_1()
                            .overflow_hidden()
                            .text_ellipsis()
                            .tooltip(move |window, cx| {
                                Tooltip::new(source_tooltip.clone()).build(window, cx)
                            })
                            .child(source_name),
                    )
                    .when(show_destination_name, |names| {
                        names
                            .child(div().flex_shrink_0().text_color(theme.subtle).child("→"))
                            .child(
                                div()
                                    .id(format!("files-transfer-destination-{}", summary.id))
                                    .min_w(px(0.))
                                    .flex_1()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(destination_tooltip.clone()).build(window, cx)
                                    })
                                    .child(destination_name),
                            )
                    }),
            );
        if compact_terminal_row {
            let compact_meta_label = match summary.status {
                TransferStatus::Succeeded => {
                    let size_label =
                        format_size(summary.total_bytes.or(Some(summary.bytes_transferred)));
                    if size_label.is_empty() {
                        transfer_status(summary.status).to_string()
                    } else {
                        format!("{} · {size_label}", transfer_status(summary.status))
                    }
                }
                _ => transfer_status(summary.status).to_string(),
            };
            let compact_meta_tooltip = status.clone();
            let percent_selector = format!("rr-files-transfer-percent-{}", summary.id);
            title = title.child(
                div()
                    .id(format!("files-transfer-status-{}", summary.id))
                    .debug_selector(move || percent_selector.clone())
                    .flex_shrink_0()
                    .text_color(status_tone)
                    .tooltip(move |window, cx| {
                        Tooltip::new(compact_meta_tooltip.clone()).build(window, cx)
                    })
                    .child(compact_meta_label),
            );
        }
        if !drag_staging
            && !matches!(
                summary.status,
                TransferStatus::Failed | TransferStatus::Cancelled
            )
        {
            let locate_label = locale::text("Show destination folder");
            let locate_tooltip = format!("{locate_label}\n{destination_location_tooltip}");
            let locate_button = crate::ui_button::icon_button(
                format!("files-locate-destination-{}", summary.id),
                gpui_kit::assets::IconName::Locate,
                locate_label.clone(),
            )
            .size(action_btn_size)
            .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                if pane.transfer_rows.iter().any(|row| row.id == locate_id) {
                    pane.locate_transfer_destination(destination_for_location.clone(), cx)
                }
            }));
            title = title.child(
                div()
                    .id(format!("files-locate-tooltip-{}", summary.id))
                    .size(action_btn_size)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(move |window, cx| {
                        Tooltip::new(locate_tooltip.clone()).build(window, cx)
                    })
                    .child(locate_button),
            );
        }
        let speed = (!is_terminal(summary.status) && summary.speed_bytes_per_second > 0)
            .then(|| format!("{}/s", format_size(Some(summary.speed_bytes_per_second))));
        let resume_label = can_resume_transfer(summary).then(|| locale::text("Resumable"));
        let retrying = pane.queue.is_retrying_transfer(&summary.id);
        let discarding = pane.queue.is_discarding_transfer(&summary.id);

        if (summary.retryable || can_resume_transfer(summary))
            && summary.retry_successor.is_none()
            && matches!(
                summary.status,
                TransferStatus::Failed | TransferStatus::Cancelled
            )
            && !drag_staging
            && !commit_unknown
        {
            let resume = can_resume_transfer(summary);
            let retry_label = if resume {
                locale::text("Resume transfer")
            } else {
                locale::text("Retry transfer")
            };
            title = title.child(
                Button::new(format!("files-retry-{}", summary.id))
                    .compact()
                    .ghost()
                    .size(action_btn_size)
                    .flex_shrink_0()
                    .icon(if resume {
                        IconName::Play
                    } else {
                        IconName::RefreshCw
                    })
                    .tooltip(retry_label.clone())
                    .accessibility_label(retry_label)
                    .loading(retrying)
                    .disabled(retrying || discarding || pane.queue.is_clearing_history())
                    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        pane.retry_transfer(retry_id.clone(), resume, cx)
                    })),
            );
        }
        if paused && summary.retry_successor.is_none() && !drag_staging && !commit_unknown {
            let discard_label = if discarding {
                locale::text("Discarding paused transfer…")
            } else {
                locale::text("Discard paused transfer (clears checkpoint)")
            };
            let discard_selector = format!("rr-files-transfer-discard-{}", summary.id);
            title = title.child(
                Button::new(format!("files-discard-{}", summary.id))
                    .compact()
                    .ghost()
                    .size(action_btn_size)
                    .flex_shrink_0()
                    .debug_selector(move || discard_selector.clone())
                    .icon(gpui_kit::assets::IconName::Trash)
                    .tooltip(discard_label.clone())
                    .accessibility_label(discard_label)
                    .loading(discarding)
                    .disabled(discarding || retrying || pane.queue.is_clearing_history())
                    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        pane.discard_paused_transfer(discard_id.clone(), cx)
                    })),
            );
        }
        if !is_terminal(summary.status) {
            let pause = !drag_staging && can_pause_transfer(summary);
            let cancelling = summary.status == TransferStatus::Cancelling
                || pane.queue.is_cancelling_transfer(&summary.id);
            let cancel_label = if cancelling {
                locale::text("Cancelling transfer…")
            } else if pause {
                locale::text("Pause transfer")
            } else {
                locale::text("Cancel transfer")
            };
            title = title.child(
                icon_button(
                    format!("files-cancel-{}", summary.id),
                    if pause {
                        IconName::Pause
                    } else {
                        IconName::Close
                    },
                    cancel_label,
                    cancelling,
                )
                .size(action_btn_size)
                .loading(cancelling)
                .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    pane.cancel_transfer(id.clone(), cx)
                })),
            );
        }
        item = item.child(title);
        if !compact_terminal_row {
            let speed_selector = format!("rr-files-transfer-speed-{}", summary.id);
            let status_tooltip = status.clone();
            item = item.child(
                div()
                    .ml(detail_indent)
                    .min_w(px(0.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.metrics.gap)
                    .text_size(theme.text_xs)
                    .child(
                        div()
                            .id(format!("files-transfer-status-{}", summary.id))
                            .flex_1()
                            .min_w_16()
                            .overflow_hidden()
                            .text_color(status_tone)
                            .text_ellipsis()
                            .tooltip(move |window, cx| {
                                Tooltip::new(status_tooltip.clone()).build(window, cx)
                            })
                            .child(crate::locale::text(status)),
                    )
                    .child(
                        div()
                            .debug_selector({
                                let selector = format!("rr-files-transfer-percent-{}", summary.id);
                                move || selector.clone()
                            })
                            .flex_shrink_0()
                            .text_color(theme.foreground)
                            .child(
                                percent
                                    .map(|value| format!("{value}%"))
                                    .unwrap_or_else(|| "—".into()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.subtle)
                            .child(progress),
                    )
                    .when_some(speed, |row, speed| {
                        row.child(
                            div()
                                .id(speed_selector.clone())
                                .debug_selector(move || speed_selector)
                                .flex_shrink_0()
                                .text_color(theme.subtle)
                                .child(speed),
                        )
                    })
                    .when_some(resume_label, |row, resume| {
                        row.child(div().flex_shrink_0().text_color(theme.accent).child(resume))
                    }),
            );
        }
        if show_progress_bar && let Some(percent) = percent {
            item = item.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .child(div().w(detail_indent).flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(theme.muted.opacity(0.16))
                            .child(
                                div()
                                    .w(relative(f32::from(percent) / 100.0))
                                    .h(px(3.))
                                    .rounded_full()
                                    .bg(status_tone),
                            ),
                    ),
            );
        }
        if summary.partial_commit {
            item = item.child(
                div()
                    .ml(detail_indent)
                    .text_size(theme.text_xs)
                    .text_color(theme.warning)
                    .child(format!(
                        "{} {} · {}",
                        locale::text("Confirmed target items"),
                        summary.commit_summary.committed_entries(),
                        format_size(Some(summary.commit_summary.committed_bytes()))
                    )),
            );
        }
        if summary.skipped.count() > 0 {
            item = item.child(skipped_entries(summary, detail_indent, &theme));
        }
        if !safe_error.is_empty() {
            item = item.child(
                div()
                    .ml(detail_indent)
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(safe_error),
            );
        }
        if summary.cleanup_pending
            && !matches!(
                summary.status,
                TransferStatus::Failed | TransferStatus::Cancelled
            )
            && recovery.is_none_or(|recovery| !recovery.commit_unknown)
        {
            item = item.child(
                div()
                    .ml(detail_indent)
                    .text_size(theme.text_xs)
                    .text_color(theme.warning)
                    .child(locale::text(
                        "Data result is final; resource cleanup is pending.",
                    )),
            );
        }
        list = list.child(item);
    }

    for recovery in orphan_recovery_records(&recovery_rows, &pane.transfer_rows) {
        let id = recovery.id.clone();
        let destination = recovery
            .actual_destination
            .clone()
            .unwrap_or(recovery.request.destination.clone());
        let label = super::endpoint_name(&destination)
            .unwrap_or_else(|| locale::text("Original destination").to_string());
        let label = if recovery.drag_staging {
            format!("{} · {label}", locale::text("Drag preparation"))
        } else {
            label
        };
        let destination_tooltip = pane.target_names.endpoint_detail(&destination);
        let dismiss_id = id.clone();
        let dismissing = pane.queue.is_dismissing_recovery(&id);
        let dismiss_label = if dismissing {
            locale::text("Deleting record…")
        } else if recovery.can_dismiss_without_live_task() {
            locale::text("Delete this recovery record; evidence stays archived")
        } else {
            locale::text(
                "Delete this recovery record; unfinished material remains and evidence stays archived",
            )
        };
        let dismiss_button = Button::new(format!("files-transfer-dismiss-{id}"))
            .compact()
            .ghost()
            .size(action_btn_size)
            .flex_shrink_0()
            .debug_selector({
                let selector = format!("rr-files-transfer-dismiss-{id}");
                move || selector.clone()
            })
            .icon(gpui_kit::assets::IconName::Trash)
            .tooltip(dismiss_label.clone())
            .accessibility_label(dismiss_label)
            .loading(dismissing)
            .disabled(dismissing)
            .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                pane.dismiss_transfer_recovery(dismiss_id.clone(), cx)
            }));
        let has_top_border = rendered_item_count > 0;
        rendered_item_count += 1;
        list = list.child(
            div()
                .px(theme.metrics.panel_padding)
                .py(theme.metrics.gap)
                .when(has_top_border, |row| {
                    row.border_t_1().border_color(theme.border)
                })
                .flex()
                .flex_col()
                .gap(theme.metrics.gap / 2.)
                .text_size(theme.text_xs)
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .flex()
                        .items_center()
                        .gap(theme.metrics.gap)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(theme.warning)
                                .child(IconName::CircleAlert),
                        )
                        .child(
                            div()
                                .id(format!("recovery-destination-{id}"))
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(destination_tooltip.clone()).build(window, cx)
                                })
                                .child(label),
                        )
                        .child(dismiss_button),
                )
                .child(div().ml(detail_indent).text_color(theme.warning).child(
                    if recovery.commit_unknown {
                        locale::text("Commit result unknown; inspect the destination manually.")
                    } else {
                        locale::text("The previous transfer result is unavailable.")
                    },
                )),
        );
    }

    let scrollable_list = div()
        .relative()
        .flex_1()
        .w_full()
        .min_h(px(0.))
        .flex()
        .overflow_hidden()
        .child(list)
        .vertical_scrollbar(&list_scroll);

    div()
        .id("files-transfer-queue")
        .debug_selector(|| "files-transfer-queue".into())
        .w_full()
        .max_h(relative(0.35))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .overflow_hidden()
        .border_t_1()
        .border_color(theme.border)
        .child(header)
        .when(expanded_with_content, |queue| queue.child(scrollable_list))
        .into_any_element()
}

fn render_transfer_scope_button(
    id: &'static str,
    label: SharedString,
    description: SharedString,
    selected: bool,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> Button {
    let segment_height = (theme.metrics.row_height - px(10.)).max(theme.metrics.icon_size);
    Button::new(id)
        .compact()
        .ghost()
        .tab_stop(true)
        .flex_shrink_0()
        .h(segment_height)
        .p_0()
        .rounded(theme.radius_sm)
        .toggled(selected)
        .debug_selector(move || id.into())
        .accessibility_label(description.clone())
        .tooltip(description)
        .child(
            div()
                .h_full()
                .rounded(theme.radius_sm)
                .flex()
                .items_center()
                .justify_center()
                .px(theme.metrics.gap * 0.75)
                .when(selected, |element| element.bg(theme.panel))
                .text_size(theme.text_xs)
                .line_height(relative(1.25))
                .font_weight(if selected {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if selected {
                    theme.foreground
                } else {
                    theme.muted
                })
                .whitespace_nowrap()
                .child(label),
        )
        .on_click(on_click)
}

fn transfer_queue_count_label(summaries: &[TransferSummary]) -> SharedString {
    let mut active = 0usize;
    let mut failed = 0usize;
    let mut paused = 0usize;
    let mut cancelled = 0usize;
    let mut completed = 0usize;
    for summary in summaries {
        match summary.status {
            TransferStatus::Failed => failed += 1,
            TransferStatus::Cancelled if is_paused(summary) => paused += 1,
            TransferStatus::Cancelled => cancelled += 1,
            TransferStatus::Succeeded | TransferStatus::Skipped | TransferStatus::Unchanged => {
                completed += 1;
            }
            _ => active += 1,
        }
    }
    let mut parts = Vec::new();
    if active > 0 {
        parts.push(locale::text(format!("{active} active")).to_string());
    }
    if failed > 0 {
        parts.push(locale::text(format!("{failed} failed")).to_string());
    }
    if paused > 0 {
        parts.push(locale::text(format!("{paused} paused")).to_string());
    }
    if cancelled > 0 {
        parts.push(locale::text(format!("{cancelled} canceled")).to_string());
    }
    if completed > 0 {
        parts.push(locale::text(format!("{completed} completed")).to_string());
    }
    if parts.is_empty() {
        locale::text("No tasks")
    } else {
        parts.join(" · ").into()
    }
}

struct TransferQueueProjection<'a> {
    visible_rows: Vec<&'a TransferSummary>,
    clearable_history_count: usize,
    active_or_attention_count: usize,
}

fn project_transfer_queue(
    summaries: &[TransferSummary],
    history_expanded: bool,
    pending_delivery: impl Fn(&TransferId) -> bool,
) -> TransferQueueProjection<'_> {
    let clearable_history_count = summaries
        .iter()
        .filter(|summary| is_clearable_history(summary) && !pending_delivery(&summary.id))
        .count();
    let active_or_attention_count = summaries
        .iter()
        .filter(|summary| needs_attention_or_is_active(summary) || pending_delivery(&summary.id))
        .count();
    let visible_rows = if history_expanded {
        summaries.iter().collect()
    } else {
        Vec::new()
    };

    TransferQueueProjection {
        visible_rows,
        clearable_history_count,
        active_or_attention_count,
    }
}

fn orphan_recovery_records<'a>(
    recovery: &'a [dustterm_application::transfers::TransferRecoveryRecord],
    summaries: &[TransferSummary],
) -> Vec<&'a dustterm_application::transfers::TransferRecoveryRecord> {
    let summary_ids = summaries
        .iter()
        .map(|summary| &summary.id)
        .collect::<BTreeSet<_>>();
    recovery
        .iter()
        .filter(|record| !summary_ids.contains(&record.id))
        .collect()
}

fn hidden_attention_count(
    summaries: &[TransferSummary],
    recovery: &[dustterm_application::transfers::TransferRecoveryRecord],
    pending_delivery: impl Fn(&TransferId) -> bool,
) -> usize {
    summaries
        .iter()
        .filter(|summary| needs_attention_or_is_active(summary) || pending_delivery(&summary.id))
        .map(|summary| &summary.id)
        .chain(
            recovery
                .iter()
                .filter(|record| recovery_needs_attention(record))
                .map(|record| &record.id),
        )
        .collect::<BTreeSet<_>>()
        .len()
}

pub(super) fn recovery_needs_attention(
    record: &dustterm_application::transfers::TransferRecoveryRecord,
) -> bool {
    !record.archived
        || record.cleanup_pending
        || record.checkpoint.is_some()
        || !record.staging_ownership.is_empty()
}

fn needs_attention_or_is_active(summary: &TransferSummary) -> bool {
    !is_terminal(summary.status)
        || summary.cleanup_pending
        || is_unknown_commit(summary)
        || is_paused(summary)
}

fn is_paused(summary: &TransferSummary) -> bool {
    summary.status == TransferStatus::Cancelled && summary.resumable
}

fn can_resume_transfer(summary: &TransferSummary) -> bool {
    summary.resumable
        && summary.retry_successor.is_none()
        && matches!(
            summary.status,
            TransferStatus::Cancelled | TransferStatus::Failed
        )
}

fn can_pause_transfer(summary: &TransferSummary) -> bool {
    summary.request.kind == TransferKind::File
        && summary.status == TransferStatus::Transferring
        && summary.phase != Some(TransferPhase::Committing)
        && summary.bytes_transferred > 0
}

fn is_unknown_commit(summary: &TransferSummary) -> bool {
    summary.failure_kind == Some(TransferFailureKind::CommitUnknown)
}

fn is_terminal(status: TransferStatus) -> bool {
    matches!(
        status,
        TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled
    )
}

fn transfer_percent(summary: &TransferSummary) -> Option<u8> {
    if summary.status == TransferStatus::Succeeded {
        return Some(100);
    }
    let total = summary.total_bytes.filter(|total| *total > 0)?;
    let percent = (u128::from(summary.bytes_transferred) * 100 / u128::from(total)).min(99);
    Some(percent as u8)
}

fn transfer_status_phase_label(
    direction: &str,
    summary: &TransferSummary,
    drag_staging: bool,
    commit_unknown: bool,
) -> String {
    let result_status = if commit_unknown {
        locale::text("Commit result unknown; inspect the destination manually").to_string()
    } else if is_paused(summary) {
        locale::text("Paused").to_string()
    } else if drag_staging && summary.status == TransferStatus::Succeeded {
        locale::text("Ready").to_string()
    } else {
        transfer_status(summary.status).to_string()
    };
    let base = format!("{direction} · {result_status}");
    let distinct_phase = (!commit_unknown && !is_terminal(summary.status))
        .then_some(summary.phase)
        .flatten()
        .filter(|phase| {
            !matches!(
                (summary.status, phase),
                (TransferStatus::Transferring, TransferPhase::Transferring)
                    | (TransferStatus::Committing, TransferPhase::Committing)
            )
        });
    let status = match distinct_phase {
        Some(phase) => format!(
            "{base} · {}",
            transfer_phase_label(phase, summary.bytes_transferred)
        ),
        None => base,
    };
    if summary.cleanup_pending
        && !matches!(
            summary.status,
            TransferStatus::Failed | TransferStatus::Cancelled
        )
    {
        format!("{} · {}", status, locale::text("resource cleanup pending"))
    } else {
        status
    }
}

fn transfer_phase_label(phase: TransferPhase, confirmed_bytes: u64) -> String {
    locale::text(match phase {
        TransferPhase::Preparing => "Preparing transfer",
        TransferPhase::Transferring => "Transferring data",
        TransferPhase::Verifying if confirmed_bytes > 0 => "Checking resume checkpoint",
        TransferPhase::Verifying => "Verifying source file",
        TransferPhase::Committing => "Committing destination",
    })
    .to_string()
}

#[cfg(test)]
#[path = "../../../../tests/unit/files_transfer_history_projection.rs"]
mod tests;

/// The entries that a folder transfer left out: the first ones here, more in the tooltip.
fn skipped_entries(
    summary: &TransferSummary,
    indent: gpui_kit::Pixels,
    theme: &ThemeTokens,
) -> impl IntoElement {
    const SHOWN: usize = 5;
    let skipped = &summary.skipped;
    let line = |entry: &TransferSkippedEntry| {
        format!("{} – {}", entry.path, skip_reason_label(entry.reason))
    };
    let all = skipped.first().iter().map(line).collect::<Vec<_>>().join("\n");
    let hidden = skipped.count().saturating_sub(SHOWN);
    div()
        .id(format!("files-transfer-skipped-{}", summary.id))
        .ml(indent)
        .flex()
        .flex_col()
        .text_size(theme.text_xs)
        .text_color(theme.warning)
        .tooltip(move |window, cx| Tooltip::new(all.clone()).build(window, cx))
        .child(format!(
            "{} {}",
            locale::text("Problems with items:"),
            skipped.count()
        ))
        .children(skipped.first().iter().take(SHOWN).map(|entry| {
            div()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(theme.muted)
                .child(line(entry))
        }))
        .when(hidden > 0, |list| {
            list.child(
                div()
                    .text_color(theme.muted)
                    .child(format!("{} {hidden}", locale::text("More:"))),
            )
        })
}

fn skip_reason_label(reason: TransferSkipReason) -> SharedString {
    locale::text(match reason {
        TransferSkipReason::Link => "skipped, symbolic link",
        TransferSkipReason::UnusableLink => "skipped, the link leads nowhere, outside or in a circle",
        TransferSkipReason::SpecialFile => "skipped, special file",
        TransferSkipReason::Unreadable => "skipped, no permission to read or in use",
        TransferSkipReason::Missing => "skipped, it no longer exists",
        TransferSkipReason::Changed => "skipped, it became shorter during the transfer",
        TransferSkipReason::ChangedCopy => "copied, but it was changing at the same time",
        TransferSkipReason::Name => "skipped, the target does not allow this name or already has it",
        TransferSkipReason::OtherType => "skipped, the target has something else under this name",
    })
}
