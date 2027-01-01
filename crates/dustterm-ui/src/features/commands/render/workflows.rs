//! Workflow editor, risk confirmation and progress.

use gpui_kit::{
    ClickEvent, Context, IntoElement,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable, Selectable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, Textarea},
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::commands::{WorkflowRun, WorkflowRunState, WorkflowStepState};
use dustterm_domain::sessions::SessionTarget;

use super::super::{CommandsView, WorkflowUnknownReview};
use crate::theme::ThemeTokens;

impl CommandsView {
    pub(super) fn render_workflows(
        &mut self,
        theme: ThemeTokens,
        _window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        let editor_locked = self.workflow_editor_locked();
        let unknown_blocks_run = self
            .workflow_unknown_review
            .as_ref()
            .is_some_and(WorkflowUnknownReview::blocks_new_run);
        let has_valid_binding = self.session_id.is_some()
            && self
                .ui_session_binding
                .as_ref()
                .is_some_and(|binding| self.session_id.as_ref() == Some(&binding.session_id));
        let quick_run_enabled = has_valid_binding && !unknown_blocks_run && !editor_locked;
        let entries = self
            .workflows
            .iter()
            .map(|workflow| {
                let id = workflow.id.clone();
                let run_id = id.clone();
                let title = workflow.title.clone();
                let step_count = workflow.steps.len();
                let step_label = crate::locale::text(format!("{step_count} steps"));
                let active = self
                    .selected_workflow
                    .as_ref()
                    .is_some_and(|selected| selected.definition.id == id);
                div()
                    .id(format!("workflow-row-{id}"))
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(theme.metrics.gap / 2.)
                    .rounded(theme.control_radius)
                    .when(active, |row| row.bg(theme.surface_selected()))
                    .child(
                        Button::new(format!("workflow-entry-{id}"))
                            .flex_1()
                            .min_w(px(0.))
                            .ghost()
                            .compact()
                            .selected(active)
                            .tab_stop(true)
                            .tooltip(title.clone())
                            .accessibility_label(title.clone())
                            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                                view.open_workflow(id.clone(), window, cx);
                            }))
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.))
                                    .flex()
                                    .items_center()
                                    .gap(theme.metrics.gap)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(theme.text_sm)
                                            .text_color(if active {
                                                theme.selected_foreground
                                            } else {
                                                theme.foreground
                                            })
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(theme.text_xs)
                                            .text_color(theme.muted)
                                            .child(step_label),
                                    ),
                            ),
                    )
                    .child(
                        crate::ui_button::icon_button(
                            format!("workflow-quick-run-{run_id}"),
                            IconName::Play,
                            crate::locale::text("Run workflow"),
                        )
                        .compact()
                        .tooltip(crate::locale::text("Run workflow"))
                        .disabled(!quick_run_enabled)
                        .on_click(cx.listener(
                            move |view, _: &ClickEvent, window, cx| {
                                view.quick_run_workflow(run_id.clone(), window, cx);
                            },
                        )),
                    )
            })
            .collect::<Vec<_>>();
        let selected_title = self
            .selected_workflow
            .as_ref()
            .map(|selected| selected.definition.title.clone())
            .unwrap_or_else(|| crate::locale::text("New workflow").to_string());
        let progress_for_run = self.workflow_progress.as_ref().filter(|progress| {
            self.workflow_run
                .as_ref()
                .is_some_and(|run| run.id() == progress.run_id)
        });
        let current_step_index = progress_for_run
            .and_then(|progress| progress.current_step_index)
            .or_else(|| self.workflow_run.as_ref().map(WorkflowRun::current_step));
        let run_state = progress_for_run
            .map(|progress| progress.state)
            .or_else(|| self.workflow_run.as_ref().map(|run| run.state()));
        let current_step = progress_for_run
            .and_then(|progress| {
                progress
                    .current_step_index
                    .and_then(|index| progress.steps.get(index).map(|step| step.state))
            })
            .or_else(|| {
                self.workflow_run
                    .as_ref()
                    .and_then(|run| run.current_result())
                    .map(|step| step.state)
            });
        let can_retry = self.workflow_binding_is_current()
            && self.workflow_run.as_ref().is_some_and(|run| {
                run.state() == WorkflowRunState::Failed
                    && matches!(
                        run.current_result().map(|step| step.state),
                        Some(WorkflowStepState::Failed | WorkflowStepState::NotStarted)
                    )
            });
        let is_waiting = run_state == Some(WorkflowRunState::AwaitingConfirmation);
        let is_running = self.workflow_running;
        let is_cancelling = is_running
            && self.workflow_control.as_ref().is_some_and(
                dustterm_application::commands::WorkflowExecutionControl::is_cancelled,
            );
        let approval_target = self
            .workflow_session_info
            .as_ref()
            .or(self.session_info.as_ref())
            .map(|session| {
                let pane = super::super::session_title(session);
                match &session.target {
                    SessionTarget::Local(_) => {
                        crate::locale::text(format!("Local terminal · {pane}")).to_string()
                    }
                    SessionTarget::Ssh(target) => {
                        crate::locale::text(format!("SSH host {} · {pane}", target.host_id))
                            .to_string()
                    }
                    _ => crate::locale::text("Unsupported terminal target").to_string(),
                }
            });
        let current_definition_step = self.selected_workflow.as_ref().and_then(|selected| {
            current_step_index.and_then(|index| selected.definition.steps.get(index))
        });
        let approval_script = current_definition_step.map(|step| step.command.clone());
        let approval_script_lines = approval_script
            .as_deref()
            .unwrap_or("")
            .split('\n')
            .map(|line| {
                div()
                    .w_full()
                    .font_family(mono_font.clone())
                    .text_size(theme.text_xs)
                    .child(line.to_owned())
            })
            .collect::<Vec<_>>();
        let approval_step = current_definition_step
            .map(|step| crate::locale::text(format!("Step: {}", step.title)).to_string());
        let can_delete = self
            .selected_workflow
            .as_ref()
            .is_some_and(|selected| selected.revision.is_some());
        let draft_matches_saved = self.workflow_draft_matches_saved(cx);
        let can_run = draft_matches_saved && quick_run_enabled;
        let save_is_primary = !is_waiting && !unknown_blocks_run && !draft_matches_saved;
        let run_is_primary = !is_waiting && !unknown_blocks_run && draft_matches_saved && can_run;
        let attempts =
            self.workflow_attempts
                .iter()
                .filter(|step| progress_for_run.is_none() || step.history_error_code.is_some())
                .map(|step| {
                    let status = step
                        .outcome
                        .as_ref()
                        .map(|outcome| format!("{outcome:?}"))
                        .or_else(|| {
                            step.error_code.map(|code| {
                                super::super::command_message(format!("Not injected: {code:?}"))
                            })
                        })
                        .unwrap_or_else(|| crate::locale::text("No result recorded").to_string());
                    div()
                        .w_full()
                        .p(theme.metrics.gap)
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap / 2.)
                        .rounded(theme.control_radius)
                        .bg(theme.content_surface())
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .child(crate::locale::text(format!("Step {}", step.step_id))),
                        )
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(crate::locale::text(status)),
                        )
                        .when(step.history_error_code.is_some(), |row| {
                            row.child(div().text_size(theme.text_xs).text_color(theme.error).child(
                            crate::locale::text(
                                "Command result was retained, but history could not be saved",
                            ),
                        ))
                        })
                })
                .collect::<Vec<_>>();
        let progress_panel = progress_for_run.map(|progress| {
            let pane = self
                .workflow_session_info
                .as_ref()
                .filter(|session| session.session_id == progress.session_id);
            let target = workflow_progress_target_label(progress, pane);
            let rows = progress
                .steps
                .iter()
                .enumerate()
                .map(|(index, step)| {
                    let status = step
                        .exit_code
                        .map(|code| crate::locale::text(format!("Exit code {code}")).to_string())
                        .or_else(|| {
                            step.error_code.map(|code| {
                                super::super::command_message(format!(
                                    "Operation did not complete: {code:?}"
                                ))
                            })
                        })
                        .or_else(|| step.message.clone())
                        .unwrap_or_else(|| workflow_step_label(step.state));
                    let failed = matches!(
                        step.state,
                        WorkflowStepState::Failed | WorkflowStepState::Unknown
                    );
                    div()
                        .w_full()
                        .p(theme.metrics.gap)
                        .rounded(theme.radius_sm)
                        .when(progress.current_step_index == Some(index), |row| {
                            row.bg(theme.surface_selected())
                        })
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap / 2.)
                        .child(div().text_size(theme.text_xs).child(format!(
                            "{}. {} · {}",
                            index + 1,
                            step.title,
                            workflow_step_label(step.state)
                        )))
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(if failed { theme.error } else { theme.muted })
                                .child(crate::locale::text(status)),
                        )
                })
                .collect::<Vec<_>>();
            div()
                .w_full()
                .p(theme.metrics.gap)
                .rounded(theme.control_radius)
                .bg(theme.content_surface())
                .flex()
                .flex_col()
                .gap(theme.metrics.gap / 2.)
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .child(crate::locale::text(format!("Run target: {target}"))),
                )
                .children(rows)
                .into_any_element()
        });
        let unknown_review_panel =
            self.workflow_unknown_review.clone().map(|review| {
                let requires_review = review.blocks_new_run();
                div()
                .id("workflow-unknown-review")
                .w_full()
                .p(theme.metrics.panel_padding)
                .rounded(theme.control_radius)
                .bg(theme.warning.opacity(0.1))
                .flex()
                .flex_col()
                .gap(theme.metrics.gap / 2.)
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(crate::locale::text(
                            "The previous workflow receipt is unknown; its result remains unknown",
                        )),
                )
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(crate::locale::text(
                            format!("Original run: {}", review.run_id),
                        )),
                )
                .child(div().text_size(theme.text_xs).child(crate::locale::text(
                    format!("Original target: {}", review.target),
                )))
                .child(div().text_size(theme.text_xs).child(crate::locale::text(
                    format!("Unconfirmed step: {}", review.step_title),
                )))
                .when(requires_review, |panel| {
                    panel.child(
                        Button::new("workflow-unknown-review-acknowledge")
                            .compact()
                            .primary()
                            .icon(IconName::Check)
                            .label(crate::locale::text(
                                "I checked the original terminal",
                            ))
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.acknowledge_workflow_unknown_review(cx);
                            })),
                    )
                })
                .when(!requires_review, |panel| {
                    panel.child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(crate::locale::text(
                                "Reviewed; the original run is still recorded as unknown",
                            )),
                    )
                })
                .into_any_element()
            });
        let step_editors = self
            .workflow_steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                let confirmation = step.definition.requires_confirmation;
                let can_move_up = index > 0;
                let can_move_down = index + 1 < self.workflow_steps.len();
                let can_remove = self.workflow_steps.len() > 1;
                div()
                    .id(format!("workflow-step-editor-{index}"))
                    .w_full()
                    .p(theme.metrics.panel_padding)
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.gap)
                    .rounded(theme.control_radius)
                    .bg(theme.content_surface())
                    .child(
                        div()
                            .flex()
                            .when(self.compact_layout, |row| row.flex_wrap())
                            .items_center()
                            .gap(theme.metrics.gap / 2.)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(theme.text_xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(crate::locale::text(format!("Step {}", index + 1))),
                            )
                            .child(
                                crate::ui_button::icon_button(
                                    format!("workflow-step-up-{index}"),
                                    IconName::ArrowUp,
                                    crate::locale::text("Move step up"),
                                )
                                .compact()
                                .tooltip(crate::locale::text("Move step up"))
                                .disabled(!can_move_up || editor_locked)
                                .on_click(cx.listener(
                                    move |view, _: &ClickEvent, _, cx| {
                                        view.move_workflow_step(index, -1, cx);
                                    },
                                )),
                            )
                            .child(
                                crate::ui_button::icon_button(
                                    format!("workflow-step-down-{index}"),
                                    IconName::ArrowDown,
                                    crate::locale::text("Move step down"),
                                )
                                .compact()
                                .tooltip(crate::locale::text("Move step down"))
                                .disabled(!can_move_down || editor_locked)
                                .on_click(cx.listener(
                                    move |view, _: &ClickEvent, _, cx| {
                                        view.move_workflow_step(index, 1, cx);
                                    },
                                )),
                            )
                            .child(
                                Checkbox::new(format!("workflow-step-confirmation-{index}"))
                                    .checked(confirmation)
                                    .label(crate::locale::text("Confirm before run"))
                                    .disabled(editor_locked)
                                    .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                                        view.set_workflow_step_confirmation(index, *checked, cx);
                                    })),
                            )
                            .child(
                                crate::ui_button::icon_button(
                                    format!("workflow-step-remove-{index}"),
                                    IconName::Trash,
                                    crate::locale::text("Remove step"),
                                )
                                .compact()
                                .text_color(theme.error)
                                .tooltip(crate::locale::text("Remove step"))
                                .disabled(!can_remove || editor_locked)
                                .on_click(cx.listener(
                                    move |view, _: &ClickEvent, _, cx| {
                                        view.remove_workflow_step(index, cx);
                                    },
                                )),
                            ),
                    )
                    .child(Input::new(&step.title).disabled(editor_locked).w_full())
                    .child(
                        Textarea::new(&step.command)
                            .disabled(editor_locked)
                            .h(px(120.))
                            .w_full(),
                    )
            })
            .collect::<Vec<_>>();

        let workflow_list = div()
            .when(self.compact_layout, |list| {
                list.w_full().flex_1().min_h(px(0.))
            })
            .when(!self.compact_layout, |list| {
                list.w(px(260.)).flex_shrink_0()
            })
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .id("workflow-list")
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme.metrics.gap)
                    .child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(crate::locale::text(format!(
                                "{} workflows",
                                self.workflows.len()
                            ))),
                    )
                    .child(
                        Button::new("workflow-new")
                            .compact()
                            .secondary()
                            .icon(IconName::Plus)
                            .label(crate::locale::text("New"))
                            .disabled(editor_locked)
                            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                view.new_workflow(window, cx);
                            })),
                    ),
            )
            .children(entries)
            .when(self.workflows.is_empty(), |list| {
                list.child(crate::ui_surface::panel_empty_state(
                    theme,
                    IconName::Play,
                    crate::locale::text("No workflows yet"),
                    Some(crate::locale::text(
                        "Create multi-step scripts to reuse routine operations.",
                    )),
                ))
            });
        let workflow_editor = div()
            .when(self.compact_layout, |editor| editor.w_full())
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .id("workflow-editor-panel")
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(theme.metrics.gap)
                    .when(self.compact_layout, |bar| {
                        bar.child(
                            Button::new("workflow-back")
                                .compact()
                                .ghost()
                                .icon(IconName::ChevronLeft)
                                .label(crate::locale::text("Back"))
                                .disabled(
                                    self.workflow_saving
                                        || self.workflow_loading
                                        || self.workflow_deleting
                                        || self.workflow_run_blocks_editor()
                                        || self.pending_workflow_transition.is_some()
                                        || self.confirm_workflow_delete,
                                )
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.back_to_compact_list(cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(theme.text_heading)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(selected_title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.metrics.gap / 2.)
                    .when(is_waiting, |bar| {
                        bar.child(
                            Button::new("workflow-confirm-step")
                                .compact()
                                .primary()
                                .icon(IconName::Check)
                                .label(crate::locale::text("Confirm and continue"))
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.confirm_workflow_step(cx);
                                })),
                        )
                    })
                    .when(can_retry, |bar| {
                        bar.child(
                            Button::new("workflow-retry-step")
                                .compact()
                                .secondary()
                                .icon(IconName::RefreshCw)
                                .label(crate::locale::text("Retry failed step"))
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.retry_workflow_step(cx);
                                })),
                        )
                    })
                    .when(is_running || is_waiting, |bar| {
                        bar.child(
                            Button::new("workflow-cancel")
                                .compact()
                                .danger()
                                .icon(IconName::X)
                                .label(if is_cancelling {
                                    crate::locale::text("Cancelling…")
                                } else {
                                    crate::locale::text("Cancel")
                                })
                                .disabled(is_cancelling)
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.cancel_workflow(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("workflow-run")
                            .compact()
                            .when(run_is_primary, Button::primary)
                            .when(!run_is_primary, Button::secondary)
                            .icon(IconName::Play)
                            .loading(is_running)
                            .label(crate::locale::text("Run"))
                            .disabled(!can_run)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.run_workflow(cx);
                            })),
                    )
                    .child(
                        Button::new("workflow-save")
                            .compact()
                            .when(save_is_primary, Button::primary)
                            .when(!save_is_primary, Button::secondary)
                            .loading(self.workflow_saving)
                            .icon(IconName::Save)
                            .label(crate::locale::text("Save"))
                            .disabled(editor_locked)
                            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                view.save_workflow(window, cx);
                            })),
                    )
                    .child(
                        Button::new("workflow-delete")
                            .compact()
                            .ghost()
                            .text_color(theme.error)
                            .icon(IconName::Trash)
                            .label(crate::locale::text("Delete"))
                            .disabled(!can_delete || editor_locked)
                            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                view.request_workflow_delete(window, cx);
                            })),
                    ),
            )
            .when(self.pending_workflow_transition.is_some(), |panel| {
                panel.child(
                    div()
                        .w_full()
                        .p(theme.metrics.panel_padding)
                        .rounded(theme.control_radius)
                        .bg(theme.panel)
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap)
                        .text_size(theme.text_xs)
                        .child(crate::locale::text(
                            "The workflow draft has unsaved changes. Choose how to proceed before switching.",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(theme.metrics.gap / 2.)
                                .child(
                                    Button::new("workflow-transition-save")
                                        .compact()
                                        .primary()
                                        .icon(IconName::Save)
                                        .label(crate::locale::text("Save and continue"))
                                        .disabled(
                                            self.workflow_saving
                                                || self.workflow_loading
                                                || self.workflow_deleting,
                                        )
                                        .on_click(cx.listener(
                                            |view, _: &ClickEvent, window, cx| {
                                                view.save_workflow(window, cx);
                                            },
                                        )),
                                )
                                .child(
                                    Button::new("workflow-transition-discard")
                                        .compact()
                                        .secondary()
                                        .icon(IconName::Undo2)
                                        .label(crate::locale::text(
                                            "Discard and continue",
                                        ))
                                        .disabled(
                                            self.workflow_saving
                                                || self.workflow_loading
                                                || self.workflow_deleting,
                                        )
                                        .on_click(cx.listener(
                                            |view, _: &ClickEvent, window, cx| {
                                                view.discard_workflow_transition(window, cx);
                                            },
                                        )),
                                )
                                .child(
                                    Button::new("workflow-transition-cancel")
                                        .compact()
                                        .ghost()
                                        .icon(IconName::X)
                                        .label(crate::locale::text("Cancel"))
                                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                            view.cancel_workflow_transition(cx);
                                        })),
                                ),
                        ),
                )
            })
            .when(self.confirm_workflow_delete, |panel| {
                panel.child(
                    div()
                        .w_full()
                        .p(theme.metrics.panel_padding)
                        .rounded(theme.control_radius)
                        .bg(theme.error.opacity(0.08))
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap)
                        .text_size(theme.text_xs)
                        .child(crate::locale::text(
                            "Deletion uses the current revision and cannot be undone.",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(theme.metrics.gap / 2.)
                                .child(
                                    Button::new("workflow-delete-confirm")
                                        .compact()
                                        .danger()
                                        .icon(IconName::Trash)
                                        .label(crate::locale::text("Confirm delete"))
                                        .on_click(cx.listener(
                                            |view, _: &ClickEvent, window, cx| {
                                                view.confirm_delete_workflow(window, cx);
                                            },
                                        )),
                                )
                                .child(
                                    Button::new("workflow-delete-cancel")
                                        .compact()
                                        .ghost()
                                        .icon(IconName::X)
                                        .label(crate::locale::text("Cancel"))
                                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                            view.cancel_workflow_delete(cx);
                                        })),
                                ),
                        ),
                )
            })
            .when_some(unknown_review_panel, |panel, review_panel| {
                panel.child(review_panel)
            })
            .when_some(run_state, |panel, state| {
                let current = current_step
                    .map(|step| {
                        super::super::command_message(
                            format!(" · Current step: {}", workflow_step_label(step)),
                        )
                    })
                    .unwrap_or_default();
                panel
                    .child(
                        div()
                            .w_full()
                            .p(theme.metrics.gap)
                            .rounded(theme.control_radius)
                            .bg(theme.content_surface())
                            .text_size(theme.text_xs)
                            .child(crate::locale::text(
                                format!("Run status: {}{current}", workflow_run_label(state)),
                            )),
                    )
                    .when(is_waiting, |panel| {
                        let target = approval_target.clone().unwrap_or_else(|| {
                            crate::locale::text(
                                "Terminal target identity is unavailable",
                            )
                            .to_string()
                        });
                        let step = approval_step.clone().unwrap_or_else(|| {
                            crate::locale::text(
                                "Current step details are unavailable; cancel and reload the workflow.",
                            )
                            .to_string()
                        });
                        panel
                            .child(
                                div()
                                    .w_full()
                                    .p(theme.metrics.gap)
                                    .rounded(theme.control_radius)
                                    .bg(theme.panel)
                                    .flex()
                                    .flex_col()
                                    .gap(theme.metrics.gap / 2.)
                                    .child(div().text_size(theme.text_xs).child(
                                        crate::locale::text(
                                            format!("Confirm target: {target}"),
                                        ),
                                    ))
                                    .child(
                                        div()
                                            .text_size(theme.text_xs)
                                            .text_color(theme.muted)
                                            .child(step),
                                    ),
                            )
                            .child(
                                div()
                                    .id("workflow-approval-script")
                                    .w_full()
                                    .max_h(px(200.))
                                    .p(theme.metrics.gap)
                                    .rounded(theme.control_radius)
                                    .border_l_2()
                                    .border_color(theme.warning)
                                    .bg(theme.code_surface())
                                    .overflow_y_scroll()
                                    .flex()
                                    .flex_col()
                                    .children(approval_script_lines),
                            )
                    })
            })
            .when_some(progress_panel, |panel, progress_panel| {
                panel.child(progress_panel)
            })
            .children(attempts)
            .child(Input::new(&self.workflow_title).disabled(editor_locked).w_full())
            .child(
                div()
                    .id("workflow-step-list")
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.gap)
                    .children(step_editors),
            )
            .child(
                Button::new("workflow-step-add")
                    .compact()
                    .secondary()
                    .icon(IconName::Plus)
                    .label(crate::locale::text("Add step"))
                    .disabled(self.workflow_steps.len() >= 40 || editor_locked)
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                        view.add_workflow_step(window, cx);
                    })),
            );
        if self.compact_layout {
            let detail = if self.compact_detail == Some(super::super::CommandsSection::Workflows) {
                workflow_editor.into_any_element()
            } else {
                workflow_list.into_any_element()
            };
            div()
                .id("command-workflows-view-compact")
                .size_full()
                .flex()
                .flex_col()
                .gap(theme.metrics.gap)
                .p(theme.metrics.panel_padding)
                .overflow_hidden()
                .child(detail)
                .into_any_element()
        } else {
            div()
                .id("command-workflows-view-wide")
                .size_full()
                .flex()
                .gap(theme.metrics.panel_padding)
                .p(theme.metrics.panel_padding)
                .overflow_hidden()
                .child(workflow_list)
                .child(workflow_editor)
                .into_any_element()
        }
    }
}

fn workflow_progress_target_label(
    progress: &dustterm_application::commands::WorkflowRunProgress,
    session: Option<&dustterm_domain::sessions::SessionInfo>,
) -> String {
    let target = match &progress.target {
        SessionTarget::Local(_) => crate::locale::text("Local terminal").to_string(),
        SessionTarget::Ssh(target) => {
            crate::locale::text(format!("SSH host {}", target.host_id)).to_string()
        }
        SessionTarget::Telnet(_) => crate::locale::text("Telnet terminal").to_string(),
        SessionTarget::Serial(_) => crate::locale::text("Serial terminal").to_string(),
        SessionTarget::Container(_) => crate::locale::text("Container terminal").to_string(),
    };
    session.map_or(target.clone(), |session| {
        format!("{target} · {}", super::super::session_title(session))
    })
}

fn workflow_run_label(state: WorkflowRunState) -> String {
    match state {
        WorkflowRunState::Ready => super::super::command_message("Ready"),
        WorkflowRunState::Running => super::super::command_message("Running"),
        WorkflowRunState::AwaitingConfirmation => {
            super::super::command_message("Awaiting confirmation")
        }
        WorkflowRunState::Completed => super::super::command_message("Completed"),
        WorkflowRunState::Failed => super::super::command_message("Failed"),
        WorkflowRunState::Cancelled => super::super::command_message("Cancelled"),
    }
}

fn workflow_step_label(state: WorkflowStepState) -> String {
    match state {
        WorkflowStepState::Pending => super::super::command_message("Pending"),
        WorkflowStepState::AwaitingConfirmation => {
            super::super::command_message("Awaiting confirmation")
        }
        WorkflowStepState::Running => super::super::command_message("Running"),
        WorkflowStepState::Succeeded => super::super::command_message("Succeeded"),
        WorkflowStepState::Failed => super::super::command_message("Failed"),
        WorkflowStepState::NotStarted => super::super::command_message("Not started"),
        WorkflowStepState::Unknown => super::super::command_message("Unknown result"),
        WorkflowStepState::Skipped => super::super::command_message("Skipped"),
    }
}
