//! Quick select on the visible text; the hint keys are not sent to the terminal.

use std::sync::Arc;

use gpui_kit::{ClipboardItem, Context, KeyDownEvent, SharedString};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_terminal::{
    QuickSelectFilter, QuickSelectMatch, filter_quick_select, find_quick_select,
    snapshot::RenderSnapshot,
};

use super::{
    RootView,
    terminal_viewport::{copy_frame_matches, verify_live_copy_frame},
};

pub(super) struct QuickSelectState {
    binding: UiSessionBinding,
    captured: RenderSnapshot,
    verification: Option<gpui_kit::Task<()>>,
    matches: Arc<[QuickSelectMatch]>,
    prefix: String,
}

impl RootView {
    pub(super) fn start_quick_select(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = self
            .logical_focused_pane_binding(cx)
            .or_else(|| self.logical_focused_terminal_view_binding(cx))
        else {
            return;
        };
        let Some(snapshot) = self.terminal_snapshot_for_binding(&binding) else {
            return;
        };
        match find_quick_select(snapshot) {
            Ok(matches) if !matches.is_empty() => {
                self.quick_select = Some(QuickSelectState {
                    binding,
                    captured: snapshot.clone(),
                    verification: None,
                    matches: Arc::from(matches),
                    prefix: String::new(),
                });
            }
            Ok(_) => {
                self.status = Some(crate::locale::text(
                    "There are no selectable items in the visible terminal.",
                ))
            }
            Err(error) => {
                self.status = Some(crate::locale::text(format!(
                    "Quick Select is unavailable: {error}"
                )))
            }
        }
        self.refresh_transient_terminal(cx);
    }

    pub(super) fn handle_quick_select_key(
        &mut self,
        binding: &UiSessionBinding,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self.quick_select.as_ref() else {
            return false;
        };
        if &state.binding != binding {
            self.quick_select = None;
            self.refresh_transient_terminal(cx);
            return false;
        }
        let current = self
            .terminal_snapshot_for_binding(binding)
            .is_some_and(|snapshot| quick_snapshot_matches(state, snapshot));
        if !current {
            self.quick_select = None;
            self.status = Some(crate::locale::text(
                "Terminal content changed; start Quick Select again.",
            ));
            self.refresh_transient_terminal(cx);
            return true;
        }
        let key = event.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("escape") {
            self.quick_select = None;
        } else if state.verification.is_some() {
            return true;
        } else if key.eq_ignore_ascii_case("backspace") {
            if let Some(state) = self.quick_select.as_mut() {
                state.prefix.pop();
            }
        } else if !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
            && let Some(character) = quick_label_character(event)
            && let Some(state) = self.quick_select.as_mut()
        {
            state.prefix.push(character);
            match filter_quick_select(&state.matches, &state.prefix) {
                QuickSelectFilter::Exact(selected) => {
                    self.commit_quick_select(selected.text, cx);
                }
                QuickSelectFilter::Candidates(candidates) if candidates.is_empty() => {
                    state.prefix.pop();
                }
                QuickSelectFilter::Candidates(_) => {}
            }
        }
        self.refresh_transient_terminal(cx);
        true
    }

    fn commit_quick_select(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(state) = self.quick_select.as_mut() else {
            return;
        };
        let binding = state.binding.clone();
        let query_binding = binding.clone();
        let captured = state.captured.clone();
        let matches = state.matches.clone();
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        state.verification = Some(cx.spawn(async move |root, cx| {
            let verified = executor
                .run(move |_| async move {
                    verify_live_copy_frame(sessions.as_ref(), &query_binding, &captured).await
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                let Some(state) = root
                    .quick_select
                    .as_ref()
                    .filter(|state| Arc::ptr_eq(&state.matches, &matches))
                else {
                    return;
                };
                if state.can_commit(
                    root.logical_focused_pane_binding(cx).as_ref(),
                    root.terminal_snapshot_for_binding(&binding),
                    verified,
                ) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                } else {
                    root.status = Some(crate::locale::text(
                        "The terminal target or content changed. Quick Select cancelled the copy.",
                    ));
                }
                root.quick_select = None;
                root.refresh_transient_terminal(cx);
            });
        }));
    }

    pub(super) fn quick_select_blocks_input(&self, binding: &UiSessionBinding) -> bool {
        self.quick_select
            .as_ref()
            .is_some_and(|state| &state.binding == binding)
    }

    pub(super) fn cancel_quick_select_for_session(
        &mut self,
        session_id: &dustterm_domain::identity::SessionId,
        cx: &mut Context<Self>,
    ) {
        if self
            .quick_select
            .as_ref()
            .is_some_and(|state| &state.binding.session_id == session_id)
        {
            self.quick_select = None;
            self.refresh_transient_terminal(cx);
        }
    }

    pub(super) fn quick_select_frame(
        &self,
        binding: Option<&UiSessionBinding>,
        snapshot: &RenderSnapshot,
    ) -> (Arc<[QuickSelectMatch]>, SharedString) {
        self.quick_select
            .as_ref()
            .filter(|state| {
                Some(&state.binding) == binding && quick_snapshot_matches(state, snapshot)
            })
            .map(|state| (state.matches.clone(), state.prefix.clone().into()))
            .unwrap_or_else(|| (Arc::from([]), SharedString::default()))
    }
}

impl QuickSelectState {
    fn can_commit(
        &self,
        focus: Option<&UiSessionBinding>,
        frame: Option<&RenderSnapshot>,
        verified: dustterm_application::AppResult<()>,
    ) -> bool {
        focus == Some(&self.binding)
            && verified.is_ok()
            && frame.is_some_and(|frame| quick_snapshot_matches(self, frame))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_quick_select.rs"]
mod tests;

fn quick_snapshot_matches(state: &QuickSelectState, snapshot: &RenderSnapshot) -> bool {
    state.binding.session_id == snapshot.session_id && copy_frame_matches(&state.captured, snapshot)
}

fn quick_label_character(event: &KeyDownEvent) -> Option<char> {
    let value = event
        .keystroke
        .key_char
        .as_deref()
        .unwrap_or(&event.keystroke.key);
    let mut chars = value.chars();
    let character = chars.next()?;
    (chars.next().is_none() && character.is_ascii_alphabetic())
        .then(|| character.to_ascii_lowercase())
}
