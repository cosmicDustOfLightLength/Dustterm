//! State and buttons of terminal recording.

use gpui_kit::{
    ClickEvent, Context, EventEmitter, IntoElement, Render, SharedString, Window,
    base::Selectable as _,
    component::{
        Disableable, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::sessions::logging::{
    SessionLogFailureReason, SessionLogFormat, SessionLogState,
};
use dustterm_domain::identity::SessionId;

use crate::theme::ThemeTokens;
use crate::ui_button::icon_button;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalLogEvent {
    Start {
        session_id: SessionId,
        format: SessionLogFormat,
    },
    Stop {
        session_id: SessionId,
    },
    Refresh {
        session_id: SessionId,
    },
}

pub struct TerminalLogControls {
    session_id: Option<SessionId>,
    selected_format: SessionLogFormat,
    state: SessionLogState,
    pending: bool,
    error: Option<String>,
}

impl EventEmitter<TerminalLogEvent> for TerminalLogControls {}

impl TerminalLogControls {
    pub fn new(session_id: Option<SessionId>) -> Self {
        Self {
            session_id,
            selected_format: SessionLogFormat::PlainText,
            state: SessionLogState::inactive(),
            pending: false,
            error: None,
        }
    }

    pub fn set_session(&mut self, session_id: Option<SessionId>, cx: &mut Context<Self>) {
        if self.session_id != session_id {
            self.session_id = session_id;
            self.selected_format = SessionLogFormat::PlainText;
            self.state = SessionLogState::inactive();
            self.pending = false;
            self.error = None;
            cx.notify();
        }
    }

    pub fn set_state(
        &mut self,
        session_id: &SessionId,
        state: SessionLogState,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        if state.active {
            self.selected_format = resolve_state_log_format(&state);
        }
        self.state = state;
        self.pending = false;
        self.error = None;
        cx.notify();
    }

    fn set_selected_format(&mut self, format: SessionLogFormat, cx: &mut Context<Self>) {
        if self.session_id.is_none()
            || self.state.active
            || self.pending
            || self.selected_format == format
        {
            return;
        }
        self.selected_format = format;
        cx.notify();
    }

    pub fn set_error(
        &mut self,
        session_id: &SessionId,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.pending = false;
        self.error = Some(message.into());
        cx.notify();
    }

    pub fn set_pending(&mut self, session_id: &SessionId, pending: bool, cx: &mut Context<Self>) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.pending = pending;
        cx.notify();
    }

    pub fn is_active(&self) -> bool {
        self.state.active
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn active_format(&self) -> Option<SessionLogFormat> {
        self.state
            .active
            .then(|| resolve_state_log_format(&self.state))
    }

    fn emit_action(&self, action: LogAction, cx: &mut Context<Self>) {
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        let event = match action {
            LogAction::Start => TerminalLogEvent::Start {
                session_id,
                format: self.selected_format,
            },
            LogAction::Stop => TerminalLogEvent::Stop { session_id },
            LogAction::Refresh => TerminalLogEvent::Refresh { session_id },
        };
        cx.emit(event);
    }
}

impl Render for TerminalLogControls {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let summary = log_status_summary(&self.state);
        let state_format = resolve_state_log_format(&self.state);
        let state_label = log_status_label(summary, state_format);
        let state_color = match summary {
            LogStatusSummary::Recording { .. } => theme.accent,
            LogStatusSummary::RecordingTruncated { .. }
            | LogStatusSummary::Truncated { .. }
            | LogStatusSummary::Failed { .. } => theme.error,
            LogStatusSummary::Saved { .. } | LogStatusSummary::NotRecording => theme.muted,
        };
        let failure = self.state.failure_reason.map(log_failure_label);
        let error = self.error.clone();
        let has_session = self.session_id.is_some();
        let format_locked = !has_session || self.state.active || self.pending;
        let active_format = if self.state.active {
            state_format
        } else {
            self.selected_format
        };
        div()
            .id("terminal-log-controls")
            .w_full()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .bg(theme.panel)
            .text_color(theme.foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(crate::locale::text("Terminal log"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(state_color)
                            .child(state_label),
                    ),
            )
            .when_some(failure, |panel, failure| {
                panel.child(div().text_size(px(11.)).text_color(theme.error).child(
                    crate::locale::text(format!("{failure}; log contents may be incomplete.")),
                ))
            })
            .when_some(error, |panel, error| {
                panel.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.error)
                        .child(crate::locale::text(error)),
                )
            })
            .child(
                div()
                    .id("terminal-log-format-selector")
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .children(
                        [
                            (
                                "terminal-log-format-plain",
                                SessionLogFormat::PlainText,
                                crate::locale::text("Plain text (.log)"),
                            ),
                            (
                                "terminal-log-format-cast",
                                SessionLogFormat::AsciicastV2,
                                crate::locale::text("Terminal replay (.cast)"),
                            ),
                        ]
                        .into_iter()
                        .map(|(id, format, label)| {
                            let selected = active_format == format;
                            Button::new(id)
                                .compact()
                                .outline()
                                .flex_auto()
                                .min_w(px(0.))
                                .label(label)
                                .selected(selected)
                                .when(selected, |button| {
                                    button
                                        .bg(theme.surface_selected())
                                        .text_color(theme.selected_foreground)
                                })
                                .disabled(format_locked)
                                .on_click(cx.listener(move |controls, _: &ClickEvent, _, cx| {
                                    controls.set_selected_format(format, cx);
                                }))
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new("terminal-log-start")
                            .compact()
                            .primary()
                            .label(if self.pending {
                                crate::locale::text("Working…")
                            } else {
                                crate::locale::text("Start recording")
                            })
                            .disabled(!has_session || self.pending || self.state.active)
                            .on_click(cx.listener(|controls, _: &ClickEvent, _, cx| {
                                controls.emit_action(LogAction::Start, cx);
                                controls.pending = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("terminal-log-stop")
                            .compact()
                            .label(crate::locale::text("Stop and refresh"))
                            .disabled(!has_session || self.pending || !self.state.active)
                            .on_click(cx.listener(|controls, _: &ClickEvent, _, cx| {
                                controls.emit_action(LogAction::Stop, cx);
                                controls.pending = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button(
                            "terminal-log-refresh",
                            gpui_kit::assets::IconName::RefreshCw,
                            crate::locale::text("Refresh terminal log status"),
                        )
                        .with_size(gpui_kit::component::Size::Medium)
                        .disabled(!has_session || self.pending)
                        .on_click(cx.listener(
                            |controls, _: &ClickEvent, _, cx| {
                                controls.emit_action(LogAction::Refresh, cx);
                                controls.pending = true;
                                cx.notify();
                            },
                        )),
                    ),
            )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LogStatusSummary {
    Recording { bytes_written: u64 },
    RecordingTruncated { bytes_written: u64 },
    Saved { bytes_written: u64 },
    Truncated { bytes_written: u64 },
    Failed { bytes_written: u64 },
    NotRecording,
}

fn resolve_state_log_format(state: &SessionLogState) -> SessionLogFormat {
    if state.format == SessionLogFormat::AsciicastV2
        || state
            .path
            .as_deref()
            .is_some_and(|path| path.ends_with(".cast"))
    {
        SessionLogFormat::AsciicastV2
    } else {
        SessionLogFormat::PlainText
    }
}

fn log_status_label(summary: LogStatusSummary, format: SessionLogFormat) -> SharedString {
    let is_cast = format == SessionLogFormat::AsciicastV2;
    match summary {
        LogStatusSummary::Recording { bytes_written } if is_cast => {
            crate::locale::text(format!("Recording (.cast) · {bytes_written} B"))
        }
        LogStatusSummary::Recording { bytes_written } => {
            crate::locale::text(format!("Recording · {bytes_written} B"))
        }
        LogStatusSummary::RecordingTruncated { bytes_written } if is_cast => crate::locale::text(
            format!("Recording (.cast) is truncated · {bytes_written} B"),
        ),
        LogStatusSummary::RecordingTruncated { bytes_written } => {
            crate::locale::text(format!("Recording is truncated · {bytes_written} B"))
        }
        LogStatusSummary::Saved { bytes_written } if is_cast => {
            crate::locale::text(format!("Saved (.cast) · {bytes_written} B"))
        }
        LogStatusSummary::Saved { bytes_written } => {
            crate::locale::text(format!("Saved · {bytes_written} B"))
        }
        LogStatusSummary::Truncated { bytes_written } if is_cast => crate::locale::text(format!(
            "Recording (.cast) was truncated · {bytes_written} B"
        )),
        LogStatusSummary::Truncated { bytes_written } => {
            crate::locale::text(format!("Recording was truncated · {bytes_written} B"))
        }
        LogStatusSummary::Failed { bytes_written } if is_cast => {
            crate::locale::text(format!("Recording (.cast) failed · {bytes_written} B"))
        }
        LogStatusSummary::Failed { bytes_written } => {
            crate::locale::text(format!("Recording failed · {bytes_written} B"))
        }
        LogStatusSummary::NotRecording => crate::locale::text("Not recording"),
    }
}

fn log_status_summary(state: &SessionLogState) -> LogStatusSummary {
    if state.active && state.truncated {
        LogStatusSummary::RecordingTruncated {
            bytes_written: state.bytes_written,
        }
    } else if state.active {
        LogStatusSummary::Recording {
            bytes_written: state.bytes_written,
        }
    } else if state.truncated {
        LogStatusSummary::Truncated {
            bytes_written: state.bytes_written,
        }
    } else if state.failure_reason.is_some() {
        LogStatusSummary::Failed {
            bytes_written: state.bytes_written,
        }
    } else if state.path.is_some() {
        LogStatusSummary::Saved {
            bytes_written: state.bytes_written,
        }
    } else {
        LogStatusSummary::NotRecording
    }
}

fn log_failure_label(reason: SessionLogFailureReason) -> String {
    match reason {
        SessionLogFailureReason::QueueFull => {
            crate::locale::text("The log queue is full.").to_string()
        }
        SessionLogFailureReason::SequenceGap => {
            crate::locale::text("An output chunk is missing.").to_string()
        }
        SessionLogFailureReason::WriterIo => {
            crate::locale::text("Writing the log failed.").to_string()
        }
        SessionLogFailureReason::WriterStopped => {
            crate::locale::text("The log writer stopped.").to_string()
        }
        SessionLogFailureReason::Shutdown => {
            crate::locale::text("The application is shutting down.").to_string()
        }
        SessionLogFailureReason::RedactionSafetyLimit => {
            crate::locale::text("The redaction safety limit was reached.").to_string()
        }
    }
}

#[derive(Clone, Copy)]
enum LogAction {
    Start,
    Stop,
    Refresh,
}

#[cfg(test)]
#[path = "../../../tests/unit/terminal_log_status.rs"]
mod tests;
