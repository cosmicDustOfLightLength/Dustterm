//! Jumps between prompts and copies the last output; it relies on real shell marks, not on the
//! screen text.

use gpui_kit::{ClipboardItem, Context};
use dustterm_application::{AppError, sessions::UiSessionBinding};

use super::RootView;

#[cfg(test)]
#[path = "../../tests/unit/root_prompt_actions_wp3b.rs"]
mod tests;

const MAX_COMMAND_OUTPUT_BYTES: usize = 1024 * 1024;

fn adjacent_prompt_offset(
    markers: &[dustterm_terminal::snapshot::TerminalPromptMarker],
    current: usize,
    previous: bool,
) -> Option<usize> {
    if previous {
        markers
            .iter()
            .filter_map(|marker| usize::try_from(-i128::from(marker.absolute_line)).ok())
            .filter(|offset| *offset > current)
            .min()
    } else if current == 0 {
        None
    } else {
        markers
            .iter()
            .filter_map(|marker| usize::try_from((-i128::from(marker.absolute_line)).max(0)).ok())
            .filter(|offset| *offset < current)
            .max()
            .or(Some(0))
    }
}

impl RootView {
    pub(super) fn jump_to_adjacent_prompt(&mut self, previous: bool, cx: &mut Context<Self>) {
        let Some(binding) = self.logical_focused_terminal_view_binding(cx) else {
            return;
        };
        let offset = self
            .terminal_snapshot_for_binding(&binding)
            .and_then(|snapshot| {
                adjacent_prompt_offset(
                    &snapshot.prompt_markers,
                    snapshot.scrollback_offset,
                    previous,
                )
            });
        if let Some(offset) = offset {
            self.handle_terminal_viewport_scroll(binding, offset, cx);
        } else {
            self.status = Some(crate::locale::text("No adjacent prompt was found."));
            cx.notify();
        }
    }

    pub(super) fn copy_last_command_output(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = self.logical_focused_terminal_view_binding(cx) else {
            return;
        };
        if self.terminal_snapshot_for_binding(&binding).is_none() {
            return;
        }
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let callback_binding = binding.clone();
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |cancel| async move {
                    let context = sessions
                        .terminal_command_context(binding.session_id.clone())
                        .await?;
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("The terminal action was cancelled"));
                    }
                    if !binding_matches_context(&binding, &context) {
                        return Err(AppError::conflict("The terminal reconnected; run the action again"));
                    }
                    let text = sessions
                        .last_command_output(binding.session_id.clone(), MAX_COMMAND_OUTPUT_BYTES)
                        .await?;
                    let current = sessions
                        .terminal_command_context(binding.session_id.clone())
                        .await?;
                    if !binding_matches_context(&binding, &current) {
                        return Err(AppError::conflict("The terminal reconnected; run the action again"));
                    }
                    Ok(text)
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                if root.logical_focused_terminal_view_binding(cx).as_ref()
                    != Some(&callback_binding)
                    || root
                        .terminal_snapshot_for_binding(&callback_binding)
                        .is_none()
                {
                    return;
                }
                match result {
                    Ok(Some(text)) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                    Ok(None) => {
                        root.status = Some(crate::locale::text(
                            "There is no completed command output to copy.",
                        ))
                    }
                    Err(error) => root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn binding_matches_context(
    binding: &UiSessionBinding,
    context: &dustterm_application::sessions::TerminalCommandContext,
) -> bool {
    binding.session_id == context.session_id
        && binding.owner == context.owner
        && binding.session_generation == context.session_generation
}
