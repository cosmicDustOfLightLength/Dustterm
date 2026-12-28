//! Shows only the terminal lines that contain a phrase. The terminal under it stays as it is.

use std::sync::Arc;

use dustterm_terminal::snapshot::{FilteredLines, FilteredRow, TerminalPalette};
use gpui_kit::{
    ClickEvent, ClipboardItem, Context, Entity, EventEmitter, Focusable as _, Hsla, IntoElement,
    KeyDownEvent, MouseButton, Render, StyledText, Subscription, UniformListScrollHandle, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px, uniform_list,
};

use crate::{terminal_metrics::TerminalMetrics, theme::ThemeTokens};

pub(crate) enum TerminalFilterEvent {
    Close,
    /// A click on the lines: typing goes to the terminal again.
    FocusTerminal,
}

pub(crate) struct TerminalFilter {
    input: Entity<InputState>,
    query: String,
    lines: Option<FilteredLines>,
    scroll: UniformListScrollHandle,
    _input_subscription: Subscription,
}

impl EventEmitter<TerminalFilterEvent> for TerminalFilter {}

impl TerminalFilter {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::locale::text("Show only lines with this phrase"))
        });
        let subscription = cx.subscribe(&input, |filter, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = input.read(cx).value().to_string();
                if filter.query != query {
                    filter.query = query;
                    filter.scroll.scroll_to_bottom();
                    if filter.query.is_empty() {
                        filter.lines = None;
                    }
                    cx.notify();
                }
            }
        });
        Self {
            input,
            query: String::new(),
            lines: None,
            scroll: UniformListScrollHandle::new(),
            _input_subscription: subscription,
        }
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// The phrase, and the revision of the lines already shown for it.
    pub(crate) fn wanted(&self) -> Option<(String, Option<u64>)> {
        (!self.query.is_empty()).then(|| {
            let shown = self
                .lines
                .as_ref()
                .filter(|lines| *lines.query == *self.query)
                .map(|lines| lines.revision);
            (self.query.clone(), shown)
        })
    }

    pub(crate) fn show(&mut self, lines: FilteredLines, cx: &mut Context<Self>) {
        if *lines.query != *self.query {
            return;
        }
        // New lines scroll into view only when the end was visible already.
        if self.is_at_end() {
            self.scroll.scroll_to_bottom();
        }
        self.lines = Some(lines);
        cx.notify();
    }

    /// With a zoomed interface the end is a fraction of a pixel away, so "almost" counts too.
    fn is_at_end(&self) -> bool {
        let list = self.scroll.0.borrow();
        let handle = &list.base_handle;
        handle.max_offset().y + handle.offset().y <= px(4.)
    }

    /// Forgets the lines of the previous connection.
    pub(crate) fn forget_lines(&mut self) {
        self.lines = None;
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(lines) = self.lines.as_ref() {
            cx.write_to_clipboard(ClipboardItem::new_string(lines.text()));
        }
    }

    /// The lines that cover the terminal; nothing without a phrase.
    pub(crate) fn render_lines(
        &self,
        entity: &Entity<Self>,
        palette: TerminalPalette,
        metrics: &TerminalMetrics,
        background: Hsla,
        window: &Window,
    ) -> Option<impl IntoElement + use<>> {
        if self.query.is_empty() {
            return None;
        }
        let rows = self
            .lines
            .as_ref()
            .map(|lines| lines.rows.clone())
            .unwrap_or_else(|| Arc::from([]));
        let style = metrics.text_style(window);
        let contrast = metrics.minimum_contrast;
        let line_height = px(metrics.line_height);
        let entity = entity.clone();
        Some(
            div()
                .id("terminal-filter-lines")
                .absolute()
                .inset_0()
                .occlude()
                .bg(background)
                .px(px(metrics.inset))
                .py(px(metrics.inset))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    entity.update(cx, |_, cx| cx.emit(TerminalFilterEvent::FocusTerminal));
                })
                .child(
                    uniform_list("terminal-filter-list", rows.len(), move |range, _, _| {
                        range
                            .map(|index| {
                                let (text, runs) =
                                    filtered_row_text(&rows[index], &style, &palette, contrast);
                                div()
                                    .h(line_height)
                                    .whitespace_nowrap()
                                    .font_family(style.font_family.clone())
                                    .text_size(style.font_size)
                                    .line_height(line_height)
                                    .child(StyledText::new(text).with_runs(runs))
                            })
                            .collect::<Vec<_>>()
                    })
                    .track_scroll(&self.scroll)
                    .size_full(),
                ),
        )
    }
}

fn filtered_row_text(
    row: &FilteredRow,
    style: &gpui_kit::TextStyle,
    palette: &TerminalPalette,
    contrast: f32,
) -> (String, Vec<gpui_kit::TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    for run in row.runs.iter() {
        let start = text.len();
        // A tab fills its cells with spaces already.
        text.push_str(&run.text.replace('\t', " "));
        let end = text.len();
        // The found phrase gets its own colour, so the run is cut around it.
        let mut from = start;
        while from < end {
            let inside = row.matches.iter().find(|found| found.contains(&from));
            let to = match inside {
                Some(found) => found.end.min(end),
                None => row
                    .matches
                    .iter()
                    .map(|found| found.start)
                    .filter(|start| *start > from)
                    .min()
                    .map_or(end, |next| next.min(end)),
            };
            runs.push(crate::terminal_canvas::filtered_text_run(
                style,
                to - from,
                run.style,
                inside.is_some(),
                palette,
                contrast,
            ));
            from = to;
        }
    }
    (text, runs)
}

/// The bar with the text field.
impl Render for TerminalFilter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let found = self.lines.as_ref().map(|lines| lines.total);
        let hidden = self.lines.as_ref().is_some_and(|lines| lines.total > lines.shown);
        div()
            .id("terminal-filter")
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.materials.terminal_header)
            // The pane would give the focus back to the terminal.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(TerminalFilterEvent::Close);
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(Input::new(&self.input).small().cleanable(true)),
            )
            .children(found.map(|count| {
                div()
                    .flex_shrink_0()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(if hidden {
                        crate::locale::text(format!("Lines: {count}, newest shown"))
                    } else {
                        crate::locale::text(format!("Lines: {count}"))
                    })
            }))
            .child(
                Button::new("terminal-filter-copy")
                    .compact()
                    .ghost()
                    .icon(IconName::Copy)
                    .disabled(found.unwrap_or(0) == 0)
                    .tooltip(crate::locale::text("Copy the shown lines"))
                    .on_click(cx.listener(|filter, _: &ClickEvent, _, cx| filter.copy(cx))),
            )
            .child(
                Button::new("terminal-filter-close")
                    .compact()
                    .ghost()
                    .icon(IconName::X)
                    .tooltip(crate::locale::text("Close the filter"))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(TerminalFilterEvent::Close);
                    })),
            )
    }
}
