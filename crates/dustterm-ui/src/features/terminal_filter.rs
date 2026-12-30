//! Shows only the terminal lines that contain a phrase. The terminal under it stays as it is.

mod selection;

use std::{cell::Cell, sync::Arc, time::Duration};

use dustterm_terminal::snapshot::{FilteredLines, FilteredRow, TerminalPalette};
use gpui_kit::{
    ClickEvent, ClipboardItem, Context, Entity, EventEmitter, Focusable as _, Hsla,
    IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, ScrollEvent, StyledText, Subscription, Task,
    UniformListScrollHandle, Window,
    assets::IconName,
    canvas,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem},
    },
    div,
    prelude::*,
    point, px, uniform_list,
};

use self::selection::{Selection, TextPoint, Unit};
use crate::root::terminal_wheel::TerminalWheelAccumulator;
use crate::{terminal_metrics::TerminalMetrics, theme::ThemeTokens};

pub(crate) const FILTER_SELECTED: &str = "Filter the selected text";

pub(crate) enum TerminalFilterEvent {
    Close,
    /// A click on the lines: typing goes to the terminal again.
    FocusTerminal,
    /// The mouse button was released over a new selection.
    Selected,
    /// Ctrl and the wheel: this many steps larger or smaller text.
    Zoom(i8),
}

pub(crate) struct TerminalFilter {
    input: Entity<InputState>,
    query: String,
    lines: Option<FilteredLines>,
    scroll: UniformListScrollHandle,
    line_height: Cell<f32>,
    selection: Option<Selection>,
    /// Present while the mouse button is down; scrolls when the pointer leaves the lines.
    drag: Option<Task<()>>,
    pointer: Point<Pixels>,
    wheel: TerminalWheelAccumulator,
    /// New lines wait below while something is selected, so the text does not run away.
    waiting_at_end: bool,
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
                filter.look_for(query, cx);
            }
        });
        Self {
            input,
            query: String::new(),
            lines: None,
            scroll: UniformListScrollHandle::new(),
            line_height: Cell::new(0.),
            selection: None,
            drag: None,
            pointer: Point::default(),
            wheel: TerminalWheelAccumulator::default(),
            waiting_at_end: false,
            _input_subscription: subscription,
        }
    }

    fn look_for(&mut self, query: String, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query;
            self.selection = None;
            self.drag = None;
            self.waiting_at_end = false;
            self.scroll.scroll_to_bottom();
            if self.query.is_empty() {
                self.lines = None;
            }
            cx.notify();
        }
    }

    /// Looks for the selected text; of several lines the first one that is not empty.
    pub(crate) fn look_for_selected(
        &mut self,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(phrase) = selected.lines().map(str::trim).find(|line| !line.is_empty()) {
            self.input
                .update(cx, |input, cx| input.set_value(phrase.to_owned(), window, cx));
            self.look_for(phrase.to_owned(), cx);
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
        if let Some(selection) = self.selection.as_ref() {
            self.waiting_at_end |= self.is_at_end();
            if let Some(old) = self.lines.as_ref() {
                self.keep_position(old, &lines);
                // Another text may have taken the place of the selected one, for example after
                // clearing the terminal. Lines that only left the history are fine.
                let before = selection.text(&old.rows);
                if self.drag.is_none() && !before.ends_with(&selection.text(&lines.rows)) {
                    self.selection = None;
                }
            }
        } else if self.is_at_end() {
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
        self.selection = None;
        self.drag = None;
        self.waiting_at_end = false;
    }

    /// Whether the found lines cover the terminal.
    pub(crate) fn is_active(&self) -> bool {
        !self.query.is_empty()
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        let text = self.selection.as_ref()?.text(&self.lines.as_ref()?.rows);
        (!text.is_empty()).then_some(text)
    }

    /// Returns whether something was selected.
    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) -> bool {
        self.drag = None;
        let selected = self.selection.take().is_some_and(|selection| !selection.is_empty());
        if std::mem::take(&mut self.waiting_at_end) {
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
        selected
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection = self.lines.as_ref().and_then(|lines| Selection::all(&lines.rows));
        cx.notify();
    }

    /// Rows that left the top of the list must not move the text under the pointer.
    fn keep_position(&self, old: &FilteredLines, new: &FilteredLines) {
        let Some(first) = new.rows.first() else {
            return;
        };
        let gone = old.rows.iter().take_while(|row| row.line < first.line).count();
        if gone > 0 {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let offset = handle.offset();
            let moved = offset.y + px(gone as f32 * self.line_height.get());
            handle.set_offset(point(offset.x, moved.min(px(0.))));
        }
    }

    /// The place in the text under a point of the window.
    fn text_point(
        &self,
        position: Point<Pixels>,
        style: &gpui_kit::TextStyle,
        window: &mut Window,
    ) -> Option<TextPoint> {
        let rows = &self.lines.as_ref()?.rows;
        let handle = self.scroll.0.borrow().base_handle.clone();
        let bounds = handle.bounds();
        let top = bounds.top() + handle.offset().y;
        let y = position.y.clamp(bounds.top(), bounds.bottom() - px(1.));
        let index = ((y - top).as_f32() / self.line_height.get().max(1.)).floor().max(0.);
        let Some(row) = rows.get(index as usize) else {
            return rows.last().map(TextPoint::end_of);
        };
        if position.y < bounds.top() {
            return Some(TextPoint { line: row.line, byte: 0 });
        }
        if position.y > bounds.bottom() {
            return Some(TextPoint::end_of(row));
        }
        let text = selection::row_text(row);
        let runs = [style.to_run(text.len())];
        let size = style.font_size.to_pixels(window.rem_size());
        let shaped = window.text_system().shape_line(text.into(), size, &runs, None);
        Some(TextPoint {
            line: row.line,
            byte: shaped.closest_index_for_x((position.x - bounds.left()).max(px(0.))),
        })
    }

    fn start_selection(
        &mut self,
        event: &MouseDownEvent,
        style: &gpui_kit::TextStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = self.text_point(event.position, style, window);
        let kept = self.selection.take().filter(|_| event.modifiers.shift);
        let (Some(place), Some(lines)) = (place, self.lines.as_ref()) else {
            return;
        };
        self.selection = Some(match kept {
            Some(mut selection) => {
                selection.extend(place, &lines.rows);
                selection
            }
            None => Selection::new(place, Unit::for_clicks(event.click_count), &lines.rows),
        });
        self.pointer = event.position;
        self.drag = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                if this.update(cx, |filter, cx| filter.scroll_while_dragging(cx)).is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn scroll_while_dragging(&mut self, cx: &mut Context<Self>) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let bounds = handle.bounds();
        let (down, distance) = if self.pointer.y < bounds.top() {
            (false, bounds.top() - self.pointer.y)
        } else if self.pointer.y > bounds.bottom() {
            (true, self.pointer.y - bounds.bottom())
        } else {
            return;
        };
        let height = self.line_height.get().max(1.);
        let step = px(height * (1. + distance.as_f32() / height).min(10.));
        if !down {
            self.waiting_at_end = false;
        }
        let offset = handle.offset();
        let y = if down { offset.y - step } else { offset.y + step };
        let y = y.clamp(-handle.max_offset().y, px(0.));
        handle.set_offset(point(offset.x, y));
        let edge = if down { bounds.size.height - px(1.) } else { px(0.) };
        let index = ((edge - y).as_f32() / height).max(0.) as usize;
        let (Some(lines), Some(selection)) = (self.lines.as_ref(), self.selection.as_mut()) else {
            return;
        };
        if let Some(row) = lines.rows.get(index).or(lines.rows.last()) {
            let place = if down {
                TextPoint::end_of(row)
            } else {
                TextPoint { line: row.line, byte: 0 }
            };
            selection.extend(place, &lines.rows);
        }
        cx.notify();
    }

    fn drag_selection(
        &mut self,
        position: Point<Pixels>,
        style: &gpui_kit::TextStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pointer = position;
        let place = self.text_point(position, style, window);
        if let (Some(place), Some(lines), Some(selection)) =
            (place, self.lines.as_ref(), self.selection.as_mut())
        {
            selection.extend(place, &lines.rows);
            cx.notify();
        }
    }

    fn finish_selection(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        if self.selected_text().is_some() {
            cx.emit(TerminalFilterEvent::Selected);
        } else {
            self.clear_selection(cx);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(lines) = self.lines.as_ref() {
            cx.write_to_clipboard(ClipboardItem::new_string(lines.text()));
        }
    }

    fn zoom(&mut self, event: &ScrollEvent, line_height: Pixels, cx: &mut Context<Self>) {
        let steps = self.wheel.push(&event.delta, event.touch_phase, line_height);
        let steps = steps.vertical.clamp(-8, 8) as i8;
        if steps != 0 {
            cx.emit(TerminalFilterEvent::Zoom(steps));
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
        let previous = self.line_height.replace(metrics.line_height);
        if previous > 0. && previous != metrics.line_height {
            // Another text size keeps the same lines on the screen.
            if self.is_at_end() {
                self.scroll.scroll_to_bottom();
            } else {
                let handle = self.scroll.0.borrow().base_handle.clone();
                let offset = handle.offset();
                handle.set_offset(point(offset.x, offset.y * (metrics.line_height / previous)));
            }
        }
        let selection = self.selection.clone();
        let (down_entity, down_style) = (entity.clone(), style.clone());
        let (drag_entity, drag_style) = (entity.clone(), style.clone());
        let (menu_entity, wheel_entity) = (entity.clone(), entity.clone());
        let zoom_entity = entity.clone();
        let selected = self.selected_text().is_some();
        let dragging = self.drag.is_some();
        Some(
            div()
                .id("terminal-filter-lines")
                .absolute()
                .inset_0()
                .occlude()
                .bg(background)
                .px(px(metrics.inset))
                .py(px(metrics.inset))
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    cx.stop_propagation();
                    down_entity.update(cx, |filter, cx| {
                        filter.start_selection(event, &down_style, window, cx);
                        cx.emit(TerminalFilterEvent::FocusTerminal);
                    });
                })
                .on_scroll(move |_, _, cx| {
                    wheel_entity.update(cx, |filter, _| filter.waiting_at_end = false);
                })
                .child(
                    // The list would scroll too, so Ctrl and the wheel are taken before it.
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                                if phase.capture()
                                    && event.modifiers == Modifiers::control()
                                    && bounds.contains(&event.position)
                                {
                                    zoom_entity
                                        .update(cx, |filter, cx| filter.zoom(event, line_height, cx));
                                    cx.stop_propagation();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .when(dragging, |lines| {
                    // The pointer may leave the lines, so the whole window is listened to.
                    lines.child(
                        canvas(
                            |_, _, _| (),
                            move |_, _, window, _| {
                                let move_entity = drag_entity.clone();
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, window, cx| {
                                        if phase.bubble() {
                                            move_entity.update(cx, |filter, cx| {
                                                let place = event.position;
                                                filter.drag_selection(place, &drag_style, window, cx)
                                            });
                                        }
                                    },
                                );
                                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                    if phase.bubble() && event.button == MouseButton::Left {
                                        drag_entity.update(cx, |filter, cx| {
                                            filter.finish_selection(cx)
                                        });
                                    }
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                })
                .child(
                    uniform_list("terminal-filter-list", rows.len(), move |range, _, _| {
                        range
                            .map(|index| {
                                let (text, runs) =
                                    filtered_row_text(
                                        &rows[index],
                                        selection.as_ref(),
                                        &style,
                                        &palette,
                                        contrast,
                                    );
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
                )
                .context_menu(move |menu, _, _| {
                    let item = |icon: IconName,
                                label: &'static str,
                                action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                        let entity = menu_entity.clone();
                        PopupMenuItem::new(crate::locale::text(label))
                            .icon(icon)
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |filter, cx| action(filter, window, cx))
                            })
                    };
                    let menu = if selected {
                        menu.item(item(IconName::Copy, "Copy", |filter, _, cx| {
                            if let Some(text) = filter.selected_text() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }))
                        .item(item(IconName::ListFilter, FILTER_SELECTED, |filter, window, cx| {
                            if let Some(text) = filter.selected_text() {
                                filter.look_for_selected(&text, window, cx);
                            }
                        }))
                        .item(item(IconName::SquareX, "Clear selection", |filter, _, cx| {
                            filter.clear_selection(cx);
                        }))
                        .separator()
                    } else {
                        menu
                    };
                    menu.item(item(IconName::SquareDashed, "Select all", |filter, _, cx| {
                        filter.select_all(cx)
                    }))
                        .item(item(IconName::ClipboardList, "Copy the shown lines", |filter, _, cx| {
                            filter.copy(cx)
                        }))
                }),
        )
    }
}

fn filtered_row_text(
    row: &FilteredRow,
    selection: Option<&Selection>,
    style: &gpui_kit::TextStyle,
    palette: &TerminalPalette,
    contrast: f32,
) -> (String, Vec<gpui_kit::TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    let selected = selection.map_or(0..0, |selection| selection.range_in(row));
    for run in row.runs.iter() {
        let start = text.len();
        // A tab fills its cells with spaces already.
        text.push_str(&run.text.replace('\t', " "));
        let end = text.len();
        // The found phrase gets its own colour, so the run is cut around it.
        let mut from = start;
        while from < end {
            let inside = row.matches.iter().find(|found| found.contains(&from));
            let is_selected = selected.contains(&from);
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
            let to = [selected.start, selected.end]
                .into_iter()
                .filter(|edge| *edge > from)
                .fold(to, usize::min);
            runs.push(crate::terminal_canvas::filtered_text_run(
                style,
                to - from,
                run.style,
                inside.is_some(),
                is_selected,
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
        // The field changes its colour as soon as the phrase works; yellow when nothing has it.
        let active = self.is_active().then(|| match found {
            Some(0) => theme.warning,
            _ => theme.accent,
        });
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
                    .child(
                        Input::new(&self.input)
                            .small()
                            .cleanable(true)
                            .when_some(active, |input, color| {
                                input.bg(color.opacity(0.22)).border_color(color)
                            }),
                    ),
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
