//! Chooses the targets of a broadcast; nothing is sent before the user starts it.

use std::collections::BTreeSet;

use gpui_kit::{
    ClickEvent, Context, EventEmitter, IntoElement, Render, Window,
    component::{
        Disableable, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::identity::SessionId;

use crate::theme::ThemeTokens;

const MAX_BROADCAST_TARGETS: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BroadcastTargetProjection {
    pub session_id: SessionId,
    pub title: String,
    pub available: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BroadcastEvent {
    Start { session_ids: Vec<SessionId> },
    Stop,
    Cancel,
}

pub struct BroadcastTargetPicker {
    targets: Vec<BroadcastTargetProjection>,
    selected: BTreeSet<SessionId>,
    active: bool,
    pending: bool,
    error: Option<String>,
}

impl EventEmitter<BroadcastEvent> for BroadcastTargetPicker {}

impl BroadcastTargetPicker {
    pub fn new(targets: Vec<BroadcastTargetProjection>) -> Self {
        Self {
            targets,
            selected: BTreeSet::new(),
            active: false,
            pending: false,
            error: None,
        }
    }

    pub fn set_targets(
        &mut self,
        mut targets: Vec<BroadcastTargetProjection>,
        cx: &mut Context<Self>,
    ) {
        for stale_id in self.selected.iter() {
            if !targets.iter().any(|target| &target.session_id == stale_id) {
                targets.push(BroadcastTargetProjection {
                    session_id: stale_id.clone(),
                    title: crate::locale::text("The target session is no longer available")
                        .to_string(),
                    available: false,
                });
            }
        }
        self.targets = targets;
        cx.notify();
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        self.pending = false;
        self.error = None;
        if !active {
            self.selected.clear();
        }
        cx.notify();
    }

    pub fn set_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        self.pending = pending;
        if pending {
            self.error = None;
        }
        cx.notify();
    }

    pub fn set_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.pending = false;
        self.error = Some(message.into());
        cx.notify();
    }

    pub fn selected_targets(&self) -> Vec<SessionId> {
        self.selected.iter().cloned().collect()
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn cancel_selection(&mut self, cx: &mut Context<Self>) {
        self.cancel(cx);
    }

    fn set_target_selected(
        &mut self,
        session_id: &SessionId,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        if self.pending || self.active {
            return;
        }
        let changed = if selected {
            let available = self
                .targets
                .iter()
                .any(|target| &target.session_id == session_id && target.available);
            available
                && self.selected.len() < MAX_BROADCAST_TARGETS
                && self.selected.insert(session_id.clone())
        } else {
            self.selected.remove(session_id)
        };
        if changed {
            cx.notify();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.active
            || self.pending
            || self.selected.is_empty()
            || self.selected.len() > MAX_BROADCAST_TARGETS
        {
            return;
        }
        let all_available = self.selected.iter().all(|session_id| {
            self.targets
                .iter()
                .any(|target| &target.session_id == session_id && target.available)
        });
        if all_available {
            self.pending = true;
            self.error = None;
            cx.emit(BroadcastEvent::Start {
                session_ids: self.selected_targets(),
            });
            cx.notify();
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.active || self.pending {
            return;
        }
        self.selected.clear();
        self.error = None;
        cx.emit(BroadcastEvent::Cancel);
        cx.notify();
    }
}

impl Render for BroadcastTargetPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        if self.active {
            let error = self.error.clone();
            let mut panel = div()
                .id("terminal-broadcast-active")
                .px_2()
                .py_1()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .bg(theme.panel)
                .text_color(theme.accent)
                .child(div().flex_1().min_w_0().child(crate::locale::text(format!(
                    "Broadcast input is active · {} targets",
                    self.selected.len()
                ))))
                .child(
                    Button::new("terminal-broadcast-stop")
                        .compact()
                        .outline()
                        .label(if self.pending {
                            crate::locale::text("Stopping…")
                        } else {
                            crate::locale::text("Stop broadcast")
                        })
                        .disabled(self.pending)
                        .on_click(cx.listener(|picker, _: &ClickEvent, _, cx| {
                            if picker.pending {
                                return;
                            }
                            picker.pending = true;
                            cx.emit(BroadcastEvent::Stop);
                            cx.notify();
                        })),
                )
                .into_any_element();
            if let Some(error) = error {
                panel = div()
                    .id("terminal-broadcast-active-with-error")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(panel)
                    .child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.error)
                            .child(crate::locale::text(error)),
                    )
                    .into_any_element();
            }
            return panel;
        }

        let target_rows = self
            .targets
            .iter()
            .map(|target| {
                let session_id = target.session_id.clone();
                let selected = self.selected.contains(&session_id);
                let unavailable = !target.available;
                let disabled = self.pending
                    || unavailable && !selected
                    || self.selected.len() >= MAX_BROADCAST_TARGETS && !selected;
                let label = if unavailable {
                    crate::locale::text(format!("{} · unavailable", target.title))
                } else {
                    crate::locale::text(target.title.clone())
                };
                let selector = format!("terminal-broadcast-target-{}", session_id.as_str());
                Checkbox::new(selector.clone())
                    .debug_selector(move || selector)
                    .w_full()
                    .min_w(px(0.))
                    .py_1()
                    .small()
                    .checked(selected)
                    .disabled(disabled)
                    .label(label)
                    .on_change(cx.listener(move |picker, checked: &bool, _, cx| {
                        picker.set_target_selected(&session_id, *checked, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let can_start = !self.pending
            && !self.selected.is_empty()
            && self.selected.len() <= MAX_BROADCAST_TARGETS
            && self.selected.iter().all(|session_id| {
                self.targets
                    .iter()
                    .any(|target| &target.session_id == session_id && target.available)
            });
        let error = self.error.clone();
        let mut panel = div()
            .id("terminal-broadcast-picker")
            .debug_selector(|| "terminal-broadcast-picker".to_owned())
            .w_full()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .bg(theme.panel)
            .text_color(theme.foreground)
            .child(crate::locale::text(
                "Select the terminals that will receive subsequent keyboard input.",
            ))
            .child(
                div()
                    .id("terminal-broadcast-target-list")
                    .w_full()
                    .min_h(px(0.))
                    .max_h(gpui_kit::rems(16.))
                    .overflow_y_scroll()
                    .children(target_rows),
            )
            .when(self.targets.is_empty(), |panel| {
                panel.child(
                    div()
                        .py_2()
                        .text_color(theme.muted)
                        .child(crate::locale::text(
                            "No terminals are available for broadcast.",
                        )),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(crate::locale::text(format!(
                        "{} / {MAX_BROADCAST_TARGETS} selected",
                        self.selected.len()
                    ))))
                    .child(
                        Button::new("terminal-broadcast-cancel")
                            .debug_selector(|| "terminal-broadcast-cancel".to_owned())
                            .compact()
                            .label(crate::locale::text("Cancel"))
                            .disabled(self.pending)
                            .on_click(cx.listener(|picker, _: &ClickEvent, _, cx| {
                                picker.cancel(cx);
                            })),
                    )
                    .child(
                        Button::new("terminal-broadcast-start")
                            .debug_selector(|| "terminal-broadcast-start".to_owned())
                            .compact()
                            .primary()
                            .label(if self.pending {
                                crate::locale::text("Starting…")
                            } else {
                                crate::locale::text("Start broadcast")
                            })
                            .disabled(!can_start)
                            .on_click(cx.listener(|picker, _: &ClickEvent, _, cx| {
                                picker.start(cx);
                            })),
                    ),
            );
        if let Some(error) = error {
            panel = panel.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(crate::locale::text(error)),
            );
        }
        panel.into_any_element()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/terminal_broadcast_picker.rs"]
mod tests;
