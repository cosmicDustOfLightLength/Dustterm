//! Menu with command suggestions.

use std::sync::Arc;

use gpui_kit::{
    AnyElement, ClickEvent, Context, EventEmitter, IntoElement, Render, ScrollHandle, Window,
    assets::IconName,
    component::button::{Button, ButtonVariants},
    component::tooltip::Tooltip,
    div,
    prelude::*,
    px,
};
use dustterm_application::sessions::ShellEditingUnavailableReason;
use dustterm_domain::commands::{CommandSuggestionCandidate, SuggestionProviderKind};

use super::TerminalSuggestionQueryState;
use crate::theme::ThemeTokens;

const MAX_MENU_ROWS_REM: f32 = 15.0;
const MAX_MENU_REM: f32 = 18.0;

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalSuggestionMenuProjection {
    pub request_generation: u64,
    pub state: TerminalSuggestionQueryState,
    pub partial_accept: bool,
    pub candidates: Arc<[CommandSuggestionCandidate]>,
    pub(super) selection_keys: Arc<[String]>,
    pub(super) partial_failure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalCommandSuggestionMenuEvent {
    Accept {
        request_generation: u64,
        candidate_id: String,
        partial_accept: bool,
    },
    Retry {
        request_generation: u64,
    },
    Dismiss {
        request_generation: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalCommandSuggestionMenuKey {
    Up,
    Down,
    Enter,
    Escape,
}

#[derive(Default)]
struct MenuSelection {
    generation: Option<u64>,
    candidate_ids: Vec<String>,
    candidate_keys: Vec<String>,
    selected_index: Option<usize>,
    explicitly_selected: bool,
}

impl MenuSelection {
    fn reconcile(
        &mut self,
        generation: u64,
        candidates: &[CommandSuggestionCandidate],
        keys: &[String],
    ) {
        let same_generation = self.generation == Some(generation);
        let selected_id = self
            .selected_index
            .filter(|_| same_generation)
            .and_then(|index| self.candidate_ids.get(index));
        let selected_key = self
            .selected_index
            .filter(|_| same_generation)
            .and_then(|index| self.candidate_keys.get(index));
        let candidate_ids = candidates
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect::<Vec<_>>();
        let retained_index = if same_generation {
            selected_key.and_then(|selected_key| {
                selected_id
                    .and_then(|selected_id| {
                        candidate_ids
                            .iter()
                            .zip(keys)
                            .position(|(id, key)| id == selected_id && key == selected_key)
                    })
                    .or_else(|| {
                        keys.iter()
                            .take(candidate_ids.len())
                            .position(|key| key == selected_key)
                    })
            })
        } else {
            self.explicitly_selected = false;
            None
        };
        self.selected_index = retained_index
            .or_else(|| (!self.explicitly_selected && !candidate_ids.is_empty()).then_some(0));
        self.generation = Some(generation);
        self.candidate_ids = candidate_ids;
        self.candidate_keys = keys.to_vec();
    }

    fn move_by(&mut self, delta: isize) -> bool {
        let count = self.candidate_ids.len();
        if count == 0 {
            return false;
        }
        self.selected_index = Some(match (self.selected_index, delta < 0) {
            (Some(index), true) => (index + count - 1) % count,
            (Some(index), false) => (index + 1) % count,
            (None, true) => count - 1,
            (None, false) => 0,
        });
        self.explicitly_selected = true;
        true
    }

    fn select(&mut self, generation: u64, index: usize) -> bool {
        if self.generation != Some(generation) || index >= self.candidate_ids.len() {
            return false;
        }
        self.selected_index = Some(index);
        self.explicitly_selected = true;
        true
    }

    fn selected_id(&self) -> Option<&str> {
        self.selected_index
            .and_then(|index| self.candidate_ids.get(index))
            .map(String::as_str)
    }
}

pub struct TerminalCommandSuggestionMenu {
    projection: TerminalSuggestionMenuProjection,
    selection: MenuSelection,
    scroll_handle: ScrollHandle,
}

impl EventEmitter<TerminalCommandSuggestionMenuEvent> for TerminalCommandSuggestionMenu {}

impl TerminalCommandSuggestionMenu {
    pub fn new(projection: TerminalSuggestionMenuProjection) -> Self {
        let mut selection = MenuSelection::default();
        let candidates = if projection.state == TerminalSuggestionQueryState::Ready {
            projection.candidates.as_ref()
        } else {
            &[]
        };
        let keys = if projection.state == TerminalSuggestionQueryState::Ready {
            projection.selection_keys.as_ref()
        } else {
            &[]
        };
        selection.reconcile(projection.request_generation, candidates, keys);
        Self {
            projection,
            selection,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn set_projection(
        &mut self,
        projection: TerminalSuggestionMenuProjection,
        cx: &mut Context<Self>,
    ) {
        let previous_generation = self.projection.request_generation;
        let previous_state = self.projection.state;
        let previous_index = self.selection.selected_index;
        let candidates = if projection.state == TerminalSuggestionQueryState::Ready {
            projection.candidates.as_ref()
        } else {
            &[]
        };
        let keys = if projection.state == TerminalSuggestionQueryState::Ready {
            projection.selection_keys.as_ref()
        } else {
            &[]
        };
        self.selection
            .reconcile(projection.request_generation, candidates, keys);
        if projection.state == TerminalSuggestionQueryState::Ready
            && (previous_generation != projection.request_generation
                || previous_state != TerminalSuggestionQueryState::Ready
                || previous_index != self.selection.selected_index)
            && let Some(selected_index) = self.selection.selected_index
        {
            self.scroll_handle.scroll_to_item(selected_index);
        }
        self.projection = projection;
        cx.notify();
    }

    pub fn handle_key(
        &mut self,
        key: TerminalCommandSuggestionMenuKey,
        cx: &mut Context<Self>,
    ) -> bool {
        let generation = self.projection.request_generation;
        if self.projection.state == TerminalSuggestionQueryState::Closed {
            return false;
        }
        match key {
            TerminalCommandSuggestionMenuKey::Up => {
                if self.projection.state != TerminalSuggestionQueryState::Ready
                    || !self.selection.move_by(-1)
                {
                    return false;
                }
                if let Some(selected_index) = self.selection.selected_index {
                    self.scroll_handle.scroll_to_item(selected_index);
                }
                cx.notify();
            }
            TerminalCommandSuggestionMenuKey::Down => {
                if self.projection.state != TerminalSuggestionQueryState::Ready
                    || !self.selection.move_by(1)
                {
                    return false;
                }
                if let Some(selected_index) = self.selection.selected_index {
                    self.scroll_handle.scroll_to_item(selected_index);
                }
                cx.notify();
            }
            TerminalCommandSuggestionMenuKey::Enter => match self.projection.state {
                TerminalSuggestionQueryState::Ready => {
                    if let Some(candidate_id) = self.selection.selected_id() {
                        cx.emit(TerminalCommandSuggestionMenuEvent::Accept {
                            request_generation: generation,
                            candidate_id: candidate_id.to_owned(),
                            partial_accept: self.projection.partial_accept,
                        });
                    }
                }
                TerminalSuggestionQueryState::Failed => {
                    cx.emit(TerminalCommandSuggestionMenuEvent::Retry {
                        request_generation: generation,
                    });
                }
                TerminalSuggestionQueryState::Closed
                | TerminalSuggestionQueryState::Loading
                | TerminalSuggestionQueryState::Empty
                | TerminalSuggestionQueryState::InputTooLong
                | TerminalSuggestionQueryState::Unavailable(_) => {}
            },
            TerminalCommandSuggestionMenuKey::Escape => {
                cx.emit(TerminalCommandSuggestionMenuEvent::Dismiss {
                    request_generation: generation,
                });
            }
        }
        true
    }

    fn emit_accept(&self, request_generation: u64, candidate_id: String, cx: &mut Context<Self>) {
        if self.projection.state != TerminalSuggestionQueryState::Ready
            || self.projection.request_generation != request_generation
            || !self
                .selection
                .candidate_ids
                .iter()
                .any(|current| current == &candidate_id)
        {
            return;
        }
        cx.emit(TerminalCommandSuggestionMenuEvent::Accept {
            request_generation,
            candidate_id,
            partial_accept: self.projection.partial_accept,
        });
    }

    fn render_content(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        match self.projection.state {
            TerminalSuggestionQueryState::Loading => div()
                .id("suggestion-menu-loading")
                .px_3()
                .py_4()
                .text_color(theme.muted)
                .child(crate::locale::text("Loading command suggestions…"))
                .into_any_element(),
            TerminalSuggestionQueryState::Empty => div()
                .id("suggestion-menu-empty")
                .px_3()
                .py_4()
                .text_color(theme.muted)
                .child(crate::locale::text(
                    "No suggestions match the current input.",
                ))
                .into_any_element(),
            TerminalSuggestionQueryState::Failed => {
                let generation = self.projection.request_generation;
                div()
                    .id("suggestion-menu-failed")
                    .px_3()
                    .py_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_color(theme.error)
                    .child(div().min_w_0().flex_1().child(crate::locale::text(
                        "Suggestion lookup failed. Retry or close the menu.",
                    )))
                    .child(
                        Button::new("suggestion-menu-retry")
                            .compact()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .label(crate::locale::text("Retry"))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(TerminalCommandSuggestionMenuEvent::Retry {
                                    request_generation: generation,
                                });
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            }
            TerminalSuggestionQueryState::Unavailable(reason) => div()
                .id("suggestion-menu-unavailable")
                .debug_selector(|| "suggestion-menu-unavailable".to_owned())
                .px_3()
                .py_3()
                .text_color(theme.muted)
                .child(unavailable_message(reason))
                .into_any_element(),
            TerminalSuggestionQueryState::InputTooLong => div()
                .id("suggestion-menu-input-too-long")
                .debug_selector(|| "suggestion-menu-input-too-long".to_owned())
                .px_3()
                .py_3()
                .text_color(theme.muted)
                .child(crate::locale::text(
                    "Shorten the input to restore suggestions.",
                ))
                .into_any_element(),
            TerminalSuggestionQueryState::Ready => {
                let generation = self.projection.request_generation;
                let mut rows = div()
                    .id("suggestion-menu-candidates")
                    .max_h(gpui_kit::rems(MAX_MENU_ROWS_REM))
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_1();
                for (index, candidate) in self.projection.candidates.iter().enumerate() {
                    let candidate_id = candidate.id.clone();
                    let selection_key = self.projection.selection_keys.get(index).cloned();
                    let selected_id = self.selection.selected_id();
                    let selected = selected_id == Some(candidate.id.as_str());
                    let display_text = candidate.display_text.clone();
                    let description = candidate_description(candidate);
                    let provider = provider_label(candidate.provider);
                    let activation = candidate.activation;
                    let sensitivity = candidate.sensitivity;
                    let row_background = if selected {
                        theme.surface_selected()
                    } else {
                        theme.panel
                    };
                    let row_id = format!(
                        "suggestion-menu-candidate-{generation}-{}:{}:{selection_key:?}",
                        candidate.id.len(),
                        candidate.id,
                    );
                    let title_color = if sensitivity
                        == dustterm_domain::commands::CommandSuggestionSensitivity::Dangerous
                    {
                        theme.error
                    } else {
                        theme.foreground
                    };
                    let mut row = div()
                        .id(row_id)
                        .debug_selector(move || format!("suggestion-menu-candidate-{index}"))
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded(theme.control_radius)
                        .bg(row_background)
                        .when(!selected, |row| {
                            row.hover(|style| style.bg(theme.surface_hover()))
                        })
                        .on_click(cx.listener(move |menu, _: &ClickEvent, _, cx| {
                            if menu.selection.candidate_ids.get(index) == Some(&candidate_id)
                                && selection_key.as_ref().is_some_and(|key| {
                                    menu.selection.candidate_keys.get(index) == Some(key)
                                })
                                && menu.selection.select(generation, index)
                            {
                                menu.emit_accept(generation, candidate_id.clone(), cx);
                            }
                        }))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id("suggestion-menu-candidate-title")
                                        .debug_selector(move || {
                                            format!("suggestion-menu-candidate-title-{index}")
                                        })
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(title_color)
                                        .tooltip({
                                            let text = bounded_tooltip_text(&display_text);
                                            move |window, cx| {
                                                let size = suggestion_tooltip_max_size(
                                                    window.viewport_size(),
                                                    window.rem_size(),
                                                );
                                                Tooltip::new(text.clone())
                                                    .max_w(size.width)
                                                    .max_h(size.height)
                                                    .overflow_hidden()
                                                    .build(window, cx)
                                            }
                                        })
                                        .child(display_text),
                                )
                                .child(
                                    div()
                                        .id("suggestion-menu-candidate-provider")
                                        .debug_selector(move || {
                                            format!("suggestion-menu-candidate-provider-{index}")
                                        })
                                        .flex_shrink_0()
                                        .text_size(theme.text_xs)
                                        .text_color(theme.muted)
                                        .child(provider),
                                ),
                        );
                    if let Some(description) = description {
                        let tooltip_text = bounded_tooltip_text(description);
                        row = row.child(
                            div()
                                .id("suggestion-menu-candidate-description")
                                .debug_selector(move || {
                                    format!("suggestion-menu-candidate-description-{index}")
                                })
                                .w_full()
                                .min_w_0()
                                .mt_1()
                                .truncate()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .tooltip(move |window, cx| {
                                    let size = suggestion_tooltip_max_size(
                                        window.viewport_size(),
                                        window.rem_size(),
                                    );
                                    Tooltip::new(tooltip_text.clone())
                                        .max_w(size.width)
                                        .max_h(size.height)
                                        .overflow_hidden()
                                        .build(window, cx)
                                })
                                .child(description.to_owned()),
                        );
                    }
                    if activation
                        == dustterm_domain::commands::CommandSuggestionActivation::OpenSnippetPanel
                    {
                        row = row.child(
                            div()
                                .w_full()
                                .mt_1()
                                .text_size(theme.text_xs)
                                .text_color(theme.accent)
                                .child(crate::locale::text("Selecting opens the snippets panel")),
                        );
                    }
                    rows = rows.child(row);
                }
                rows.into_any_element()
            }
            TerminalSuggestionQueryState::Closed => div().into_any_element(),
        }
    }
}

impl Render for TerminalCommandSuggestionMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.projection.state == TerminalSuggestionQueryState::Closed {
            return div().id("suggestion-menu-closed");
        }
        let theme = ThemeTokens::current(window, cx);
        let generation = self.projection.request_generation;
        div()
            .id("terminal-command-suggestion-menu")
            .debug_selector(|| "terminal-command-suggestion-menu".to_owned())
            .w_full()
            .max_h((window.rem_size() * MAX_MENU_REM).min(window.viewport_size().height))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(theme.radius_panel)
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .text_color(theme.foreground)
            .child(
                crate::ui_surface::panel_header(theme)
                    .w_full()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(crate::locale::text("Command suggestions")),
                    )
                    .child(
                        Button::new("suggestion-menu-dismiss")
                            .compact()
                            .ghost()
                            .icon(IconName::X)
                            .accessibility_label(crate::locale::text("Close suggestions"))
                            .tooltip(crate::locale::text("Close suggestions"))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(TerminalCommandSuggestionMenuEvent::Dismiss {
                                    request_generation: generation,
                                });
                            })),
                    ),
            )
            .child(self.render_content(theme, cx))
            .when(
                self.projection.partial_failure
                    && self.projection.state == TerminalSuggestionQueryState::Ready,
                |menu| {
                    menu.child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .px_3()
                            .py_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .child(crate::locale::text("Some sources are unavailable")),
                            )
                            .child(
                                Button::new("suggestion-menu-retry-partial")
                                    .compact()
                                    .ghost()
                                    .icon(IconName::RefreshCw)
                                    .label(crate::locale::text("Retry"))
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.emit(TerminalCommandSuggestionMenuEvent::Retry {
                                            request_generation: generation,
                                        });
                                    })),
                            ),
                    )
                },
            )
    }
}

fn suggestion_tooltip_max_size(
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
    rem: gpui_kit::Pixels,
) -> gpui_kit::Size<gpui_kit::Pixels> {
    gpui_kit::size(
        (viewport.width - rem * 2.).max(px(0.)).min(rem * 22.5),
        (viewport.height - rem * 2.).max(px(0.)).min(rem * 10.),
    )
}

fn candidate_description(candidate: &CommandSuggestionCandidate) -> Option<&str> {
    candidate
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| {
            !text.is_empty()
                && !(candidate.provider == SuggestionProviderKind::History && *text == "Command history")
        })
}

fn bounded_tooltip_text(text: &str) -> String {
    const MAX_TOOLTIP_CHARS: usize = 512;
    let mut chars = text.chars();
    let mut result: String = chars.by_ref().take(MAX_TOOLTIP_CHARS).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

fn unavailable_message(reason: ShellEditingUnavailableReason) -> gpui_kit::SharedString {
    match reason {
        ShellEditingUnavailableReason::Unsupported => crate::locale::text(
            "Command suggestions are unavailable for this shell. Terminal input still works.",
        ),
        ShellEditingUnavailableReason::IntegrationNotObserved => crate::locale::text(
            "Shell integration was not detected. Check the shell setup or reconnect.",
        ),
        ShellEditingUnavailableReason::KeyBindingConflict => crate::locale::text(
            "A shell key binding is already in use and was preserved. Check it and reconnect.",
        ),
        ShellEditingUnavailableReason::PromptNotReady => crate::locale::text(
            "The shell is not ready for input. Return to the prompt and reopen suggestions.",
        ),
        ShellEditingUnavailableReason::ProbeTimedOut => {
            crate::locale::text("The shell did not respond. Open a new terminal or reconnect.")
        }
        ShellEditingUnavailableReason::SessionChanged => crate::locale::text(
            "The terminal session changed. Reopen suggestions in the intended terminal.",
        ),
    }
}

fn provider_label(provider: SuggestionProviderKind) -> gpui_kit::SharedString {
    match provider {
        SuggestionProviderKind::History => crate::locale::text("History"),
        SuggestionProviderKind::LocalPath => crate::locale::text("Local path"),
        SuggestionProviderKind::LocalCommand => crate::locale::text("Local command"),
        SuggestionProviderKind::RemotePath => crate::locale::text("Remote path"),
        SuggestionProviderKind::RemoteCommand => crate::locale::text("Remote command"),
        SuggestionProviderKind::Git => "Git".into(),
        SuggestionProviderKind::Spec => crate::locale::text("Spec"),
        SuggestionProviderKind::Snippet => crate::locale::text("Snippet"),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/root_command_suggestion_menu.rs"]
mod tests;
