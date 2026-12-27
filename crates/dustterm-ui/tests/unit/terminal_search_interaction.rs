
use super::{TerminalSearchEvent, TerminalSearchToolbar, next_search_match_index};
use gpui_kit as gpui;
use gpui_kit::{
    AppContext as _, Context, Entity, EntityInputHandler, IntoElement, Render, Subscription,
    TestAppContext, VisualTestContext, Window, div, prelude::*,
};
use dustterm_domain::identity::SessionId;
use dustterm_terminal::snapshot::{
    TerminalPoint, TerminalSearchMatch, TerminalSearchRequest, TerminalSearchResult,
};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

struct SearchInteractionHarness {
    toolbar: Entity<TerminalSearchToolbar>,
    events: Rc<RefCell<Vec<TerminalSearchEvent>>>,
    _subscription: Subscription,
}

impl Render for SearchInteractionHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.toolbar.clone())
    }
}

fn fixture(cx: &mut TestAppContext) -> (Entity<SearchInteractionHarness>, &mut VisualTestContext) {
    cx.update(|app| {
        gpui::init(app);
        app.set_reduce_motion(true);
    });
    let slot = Rc::new(RefCell::new(None));
    let returned = slot.clone();
    let (_, visual) = cx.add_window_view(move |window, cx| {
        let session_id = SessionId::new();
        let toolbar = cx.new(|cx| TerminalSearchToolbar::new(Some(session_id), window, cx));
        let events = Rc::new(RefCell::new(Vec::new()));
        let recorded_events = events.clone();
        let subscription = cx.subscribe(&toolbar, move |_, _, event, _| {
            recorded_events.borrow_mut().push(event.clone());
        });
        let harness = cx.new(|_| SearchInteractionHarness {
            toolbar,
            events,
            _subscription: subscription,
        });
        *returned.borrow_mut() = Some(harness.clone());
        gpui::base::Root::new(harness, window, cx)
    });
    let harness = slot.borrow_mut().take().expect("toolbar harness mounted");
    draw(visual);
    (harness, visual)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    cx.update(|window, app| window.draw(app).clear(app));
}

fn toolbar_entity(
    harness: &Entity<SearchInteractionHarness>,
    cx: &mut VisualTestContext,
) -> Entity<TerminalSearchToolbar> {
    cx.update(|_, app| harness.read_with(app, |harness, _| harness.toolbar.clone()))
}

fn replace_query(toolbar: &Entity<TerminalSearchToolbar>, query: &str, cx: &mut VisualTestContext) {
    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |input, cx| {
                input.replace_all(query.to_owned(), window, cx);
            });
        });
    });
    cx.run_until_parked();
}

fn search_events(
    harness: &Entity<SearchInteractionHarness>,
    cx: &mut VisualTestContext,
) -> Vec<(u64, TerminalSearchRequest, bool)> {
    cx.update(|_, app| {
        harness.read_with(app, |harness, _| {
            harness
                .events
                .borrow()
                .iter()
                .filter_map(|event| match event {
                    TerminalSearchEvent::Search {
                        request_id,
                        request,
                        navigate,
                        ..
                    } => Some((*request_id, request.clone(), *navigate)),
                    _ => None,
                })
                .collect()
        })
    })
}

fn advance(cx: &mut VisualTestContext, duration: Duration) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

fn one_match_result() -> TerminalSearchResult {
    TerminalSearchResult {
        matches: Arc::from([TerminalSearchMatch {
            range: TerminalPoint { line: 1, column: 0 }..TerminalPoint { line: 1, column: 4 },
        }]),
        selected_match: Some(0),
        truncated: false,
        projection: None,
    }
}

#[gpui::test]
fn rapid_edits_preview_latest_query_and_enter_flushes_pending_or_preview(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    replace_query(&toolbar, "stale", cx);
    replace_query(&toolbar, "latest", cx);

    advance(cx, Duration::from_millis(199));
    assert!(search_events(&harness, cx).is_empty());
    advance(cx, Duration::from_millis(1));
    let searches = search_events(&harness, cx);
    assert_eq!(searches.len(), 1);
    assert_eq!(searches[0].1.query, "latest");
    assert!(!searches[0].2, "debounced input must preserve the viewport");
    cx.update(|_, app| {
        toolbar.read_with(app, |toolbar, _| {
            assert_eq!(toolbar.selected_match, None);
            assert_eq!(toolbar.matches.len(), 0);
        });
    });

    replace_query(&toolbar, "enter-before-debounce", cx);
    cx.simulate_keystrokes("enter");
    let searches = search_events(&harness, cx);
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[1].1.query, "enter-before-debounce");
    assert!(
        searches[1].2,
        "Enter must reveal the first match immediately"
    );
    advance(cx, Duration::from_millis(200));
    assert_eq!(search_events(&harness, cx).len(), 2);

    replace_query(&toolbar, "preview-in-flight", cx);
    advance(cx, Duration::from_millis(200));
    assert_eq!(search_events(&harness, cx).len(), 3);
    assert!(!search_events(&harness, cx)[2].2);
    cx.simulate_keystrokes("enter");
    let searches = search_events(&harness, cx);
    assert_eq!(searches.len(), 4);
    assert_eq!(searches[3].1.query, "preview-in-flight");
    assert!(
        searches[3].2,
        "Enter replaces a preview still scanning in the background"
    );
}

#[gpui::test]
fn ime_composition_delays_search_and_escape_does_not_dismiss(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "Combined query", None, window, cx);
                assert!(input.marked_text_range(window, cx).is_some());
            });
        });
    });
    cx.run_until_parked();
    advance(cx, Duration::from_millis(500));
    assert!(search_events(&harness, cx).is_empty());

    cx.simulate_keystrokes("escape");
    assert!(search_events(&harness, cx).is_empty());
    cx.update(|_, app| {
        harness.read_with(app, |harness, _| {
            assert!(
                !harness
                    .events
                    .borrow()
                    .iter()
                    .any(|event| matches!(event, TerminalSearchEvent::Close { .. }))
            );
        });
        toolbar.read_with(app, |toolbar, _| assert!(toolbar.is_open));
    });

    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.replace_and_mark_text_in_range(None, "Combined query", None, window, cx);
                assert!(input.marked_text_range(window, cx).is_some());
            });
        });
    });
    cx.run_until_parked();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(
        search_events(&harness, cx).is_empty(),
        "IME confirmation Enter must not navigate or submit a search"
    );
    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar
                .query
                .update(cx, |input, cx| input.unmark_text(window, cx));
        });
    });
    cx.run_until_parked();
    advance(cx, Duration::from_millis(199));
    assert!(search_events(&harness, cx).is_empty());
    advance(cx, Duration::from_millis(1));
    let searches = search_events(&harness, cx);
    let state = cx.update(|_, app| toolbar.update(app, |toolbar, cx| {
        let composing = toolbar.query_is_composing(cx);
        format!("open={} suspended={} query={:?} composing={} rev={} submitted={:?} generation={} task={}",
            toolbar.is_open, toolbar.suspended, toolbar.query.read(cx).value(), composing,
            toolbar.query_revision, toolbar.submitted_query_revision,
            toolbar.debounce_generation, toolbar.debounce_task.is_some())
    }));
    assert_eq!(searches.len(), 1, "{state}");
    assert_eq!(searches[0].1.query, "Combined query");
    assert!(!searches[0].2);
    cx.update(|_, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |_, cx| cx.notify());
        })
    });
    cx.run_until_parked();
    advance(cx, Duration::from_millis(200));
    assert_eq!(
        search_events(&harness, cx).len(),
        1,
        "post-commit repaint must not resubmit"
    );
}

#[gpui::test]
fn explicit_close_dismisses_ime_composition_and_cancels_pending_preview(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "Combined query", None, window, cx);
                assert!(input.marked_text_range(window, cx).is_some());
            });
        });
    });
    cx.run_until_parked();

    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.close(false, window, cx);
            assert!(!toolbar.is_open);
            assert!(!toolbar.query_is_composing(cx));
            assert_eq!(toolbar.query.read(cx).value(), "Combined query");
        });
    });
    cx.update(|_, app| {
        harness.read_with(app, |harness, _| {
            assert_eq!(
                harness
                    .events
                    .borrow()
                    .iter()
                    .filter(|event| matches!(event, TerminalSearchEvent::Close { .. }))
                    .count(),
                1
            );
        });
    });
    advance(cx, Duration::from_millis(500));
    assert!(search_events(&harness, cx).is_empty());
}

#[gpui::test]
fn close_reopen_and_suspend_keep_state_and_reject_late_results(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    replace_query(&toolbar, "retained query", cx);
    cx.update(|_, app| {
        toolbar.update(app, |toolbar, _| {
            toolbar.case_sensitive = true;
            toolbar.regex = true;
        });
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, app| {
        toolbar.read_with(app, |toolbar, _| {
            assert!(!toolbar.is_open);
            assert_eq!(toolbar.query.read(app).value(), "retained query");
            assert!(toolbar.case_sensitive && toolbar.regex);
        });
    });
    advance(cx, Duration::from_millis(200));
    assert!(search_events(&harness, cx).is_empty());

    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    advance(cx, Duration::from_millis(200));
    let searches = search_events(&harness, cx);
    assert_eq!(searches.len(), 1);
    assert_eq!(searches[0].1.query, "retained query");
    let old_request_id = searches[0].0;
    let session_id = cx
        .update(|_, app| toolbar.read_with(app, |toolbar, _| toolbar.session_id.clone().unwrap()));

    cx.update(|_, app| {
        toolbar.update(app, |toolbar, cx| {
            assert!(toolbar.suspend_pending(cx));
            assert!(!toolbar.suspend_pending(cx));
            toolbar.set_result(
                &session_id,
                old_request_id,
                one_match_result(),
                Some(false),
                cx,
            );
            assert!(toolbar.matches.is_empty());
            assert_eq!(toolbar.query.read(cx).value(), "retained query");
            assert!(toolbar.case_sensitive && toolbar.regex);
            assert!(toolbar.is_open);
            assert!(toolbar.suspended);
        });
    });

    cx.update(|_, app| {
        toolbar.update(app, |toolbar, cx| {
            assert!(toolbar.resume_pending(cx));
            assert!(!toolbar.resume_pending(cx));
        });
    });
    advance(cx, Duration::from_millis(200));
    let searches = search_events(&harness, cx);
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[1].1.query, "retained query");
    assert!(!searches[1].2);
}

#[gpui::test]
fn failed_query_feedback_preserves_query_and_navigation_wraps(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    replace_query(&toolbar, "[invalid", cx);
    let (session_id, request_id) = cx.update(|_, app| {
        toolbar.read_with(app, |toolbar, _| {
            (toolbar.session_id.clone().unwrap(), toolbar.request_id)
        })
    });
    cx.update(|_, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.set_error(&session_id, request_id, "Test text", cx);
            assert_eq!(toolbar.error.as_deref(), Some("Test text"));
            assert_eq!(toolbar.query.read(cx).value(), "[invalid");
        });
    });
    assert_eq!(next_search_match_index(Some(0), 3, true), Some(2));
    assert_eq!(next_search_match_index(Some(2), 3, false), Some(0));
    assert!(search_events(&harness, cx).is_empty());
}

#[gpui::test]
fn search_status_changes_do_not_move_navigation_buttons(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    replace_query(&toolbar, "needle", cx);

    for width in [440., 320.] {
        cx.update(|_, app| {
            toolbar.update(app, |toolbar, cx| {
                toolbar.set_overlay_metrics(gpui::px(width), 0, cx);
                toolbar.busy = true;
                toolbar.matches = Arc::from([]);
                toolbar.selected_match = None;
                cx.notify();
            });
        });
        draw(cx);
        let busy = cx
            .debug_bounds("terminal-search-next")
            .expect("next button");
        let count = cx
            .debug_bounds("terminal-search-count")
            .expect("status slot");

        cx.update(|_, app| {
            toolbar.update(app, |toolbar, cx| {
                toolbar.busy = false;
                toolbar.submitted_query_revision = Some(toolbar.query_revision);
                cx.notify();
            });
        });
        draw(cx);
        assert_eq!(cx.debug_bounds("terminal-search-next"), Some(busy));
        assert_eq!(cx.debug_bounds("terminal-search-count"), Some(count));

        cx.update(|_, app| {
            toolbar.update(app, |toolbar, cx| {
                let result = one_match_result();
                toolbar.matches = result.matches;
                toolbar.selected_match = result.selected_match;
                cx.notify();
            });
        });
        draw(cx);
        assert_eq!(cx.debug_bounds("terminal-search-next"), Some(busy));
        assert_eq!(cx.debug_bounds("terminal-search-count"), Some(count));
    }
}

#[gpui::test]
fn bottom_overlay_retries_top_margin_for_next_navigation(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    replace_query(&toolbar, "match", cx);
    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.set_overlay_metrics(gpui::px(440.), 3, cx);
            toolbar.submit(false, true, cx);
            let session = toolbar.session_id.clone().unwrap();
            toolbar.set_result(
                &session,
                toolbar.request_id,
                one_match_result(),
                Some(false),
                cx,
            );
            assert_eq!(
                toolbar.overlay_placement,
                super::SearchOverlayPlacement::BottomRight
            );
            toolbar.move_match(false, cx);
            toolbar.set_result(
                &session,
                toolbar.request_id,
                one_match_result(),
                Some(true),
                cx,
            );
            assert_eq!(
                toolbar.overlay_placement,
                super::SearchOverlayPlacement::TopRight
            );
            assert!(toolbar.query_focus_handle(cx).is_focused(window));
        });
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        harness.read_with(app, |harness, _| {
            assert!(harness.events.borrow().iter().any(|event| matches!(
                event,
                TerminalSearchEvent::SelectMatch {
                    safe_top_rows: 3,
                    ..
                }
            )));
        });
    });
}

#[gpui::test]
fn press_enter_submits_and_navigates_without_window_handle_reentrancy_failure(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    draw(cx);
    cx.simulate_input("match");
    draw(cx);
    cx.simulate_keystrokes("enter");
    draw(cx);

    let submissions = search_events(&harness, cx);
    assert!(
        submissions
            .iter()
            .any(|(_, request, navigate)| request.query == "match" && *navigate),
        "pressing Enter in focused search input must emit a navigating Search event, got {submissions:?}"
    );
}

#[gpui::test]
fn enter_on_focused_toolbar_button_toggles_option_instead_of_being_swallowed(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    draw(cx);
    cx.update(|window, app| window.focus_next(app));
    draw(cx);
    let query_still_focused = cx.update(|window, app| {
        toolbar.read_with(app, |toolbar, cx| {
            toolbar.query_focus_handle(cx).is_focused(window)
        })
    });
    assert!(
        !query_still_focused,
        "focus_next should move focus to toolbar button"
    );

    let before = cx.update(|_, app| toolbar.read_with(app, |toolbar, _| toolbar.case_sensitive));
    let enter = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    draw(cx);
    let after = cx.update(|_, app| toolbar.read_with(app, |toolbar, _| toolbar.case_sensitive));
    assert_ne!(
        before, after,
        "pressing Enter on focused Aa button must toggle case_sensitive"
    );
}

#[gpui::test]
fn clicking_search_input_padding_focuses_text_state(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    draw(cx);
    let input_bounds = cx
        .debug_bounds("terminal-search-query-input")
        .expect("search input bounds");
    cx.update(|window, app| window.blur(app));
    draw(cx);

    let padding_click = gpui::point(
        input_bounds.origin.x + gpui::px(2.),
        input_bounds.origin.y + input_bounds.size.height / 2.0,
    );
    cx.simulate_mouse_down(
        padding_click,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        padding_click,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    draw(cx);

    let focused = cx.update(|window, app| {
        toolbar.read_with(app, |toolbar, cx| {
            toolbar.query_focus_handle(cx).is_focused(window)
        })
    });
    assert!(
        focused,
        "clicking inside Input padding must focus InputState instead of stranding focus on frame"
    );
}

#[gpui::test]
fn mouse_option_clicks_count_click_and_keyboard_shortcuts_preserve_input_focus(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    draw(cx);
    cx.simulate_input("match");
    draw(cx);

    let case_bounds = cx
        .debug_bounds("terminal-search-case")
        .expect("case toggle button bounds");
    let case_center = gpui::point(
        case_bounds.origin.x + case_bounds.size.width / 2.0,
        case_bounds.origin.y + case_bounds.size.height / 2.0,
    );
    cx.simulate_mouse_down(
        case_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        case_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    draw(cx);
    let (case_sensitive, query_focused) = cx.update(|window, app| {
        toolbar.read_with(app, |toolbar, cx| {
            (
                toolbar.case_sensitive,
                toolbar.query_focus_handle(cx).is_focused(window),
            )
        })
    });
    assert!(case_sensitive, "clicking Aa must toggle case_sensitive");
    assert!(
        query_focused,
        "clicking Aa with mouse must keep focus in the search query input"
    );

    cx.update(|window, app| window.blur(app));
    draw(cx);
    let count_bounds = cx
        .debug_bounds("terminal-search-count")
        .expect("count slot bounds");
    let count_center = gpui::point(
        count_bounds.origin.x + count_bounds.size.width / 2.0,
        count_bounds.origin.y + count_bounds.size.height / 2.0,
    );
    cx.simulate_mouse_down(
        count_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        count_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    draw(cx);
    let focused_after_count_click = cx.update(|window, app| {
        toolbar.read_with(app, |toolbar, cx| {
            toolbar.query_focus_handle(cx).is_focused(window)
        })
    });
    assert!(
        focused_after_count_click,
        "clicking count slot on search card must focus query input instead of dead card focus"
    );

    let (case_keystroke, regex_keystroke) = if cfg!(target_os = "macos") {
        ("cmd-alt-c", "cmd-alt-r")
    } else {
        ("alt-c", "alt-r")
    };
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse(case_keystroke).unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse(regex_keystroke).unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    draw(cx);
    let (case_after_alt, regex_after_alt) = cx.update(|_, app| {
        toolbar.read_with(app, |toolbar, _| (toolbar.case_sensitive, toolbar.regex))
    });
    assert!(
        !case_after_alt,
        "case shortcut must toggle case_sensitive back off"
    );
    assert!(regex_after_alt, "regex shortcut must toggle regex on");

    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("shift-f3").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    draw(cx);
    let submissions = search_events(&harness, cx);
    assert!(
        submissions
            .iter()
            .any(|(_, req, navigate)| req.query == "match" && req.backwards && *navigate),
        "Shift+F3 must emit backwards navigating Search event, got {submissions:?}"
    );

    cx.update(|_, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.overlay_placement = super::SearchOverlayPlacement::BottomRight;
            cx.notify();
        });
    });
    replace_query(&toolbar, "", cx);
    let placement =
        cx.update(|_, app| toolbar.read_with(app, |toolbar, _| toolbar.overlay_placement));
    assert_eq!(
        placement,
        super::SearchOverlayPlacement::TopRight,
        "clearing query must reset BottomRight fallback back to TopRight"
    );
}

#[gpui::test]
fn unfocused_option_click_inline_clear_and_unmark_notify_close_the_loop(cx: &mut TestAppContext) {
    let (harness, cx) = fixture(cx);
    let toolbar = toolbar_entity(&harness, cx);
    cx.update(|window, app| toolbar.update(app, |toolbar, cx| toolbar.focus(window, cx)));
    draw(cx);
    cx.simulate_input("match");
    draw(cx);

    cx.update(|window, app| window.blur(app));
    draw(cx);
    let case_bounds = cx
        .debug_bounds("terminal-search-case")
        .expect("case toggle button bounds");
    let case_center = gpui::point(
        case_bounds.origin.x + case_bounds.size.width / 2.0,
        case_bounds.origin.y + case_bounds.size.height / 2.0,
    );
    cx.simulate_mouse_down(
        case_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        case_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    draw(cx);
    let (case_sensitive, query_focused) = cx.update(|window, app| {
        toolbar.read_with(app, |toolbar, cx| {
            (
                toolbar.case_sensitive,
                toolbar.query_focus_handle(cx).is_focused(window),
            )
        })
    });
    assert!(
        case_sensitive,
        "clicking Aa while unfocused must toggle case_sensitive"
    );
    assert!(
        query_focused,
        "clicking Aa while unfocused must reclaim focus into query input"
    );

    cx.update(|_, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.overlay_placement = super::SearchOverlayPlacement::BottomRight;
            cx.notify();
        });
    });
    draw(cx);
    let input_bounds = cx
        .debug_bounds("terminal-search-query-input")
        .expect("search input bounds");
    let clear_point = gpui::point(
        input_bounds.origin.x + input_bounds.size.width - gpui::px(18.),
        input_bounds.origin.y + input_bounds.size.height / 2.0,
    );
    cx.simulate_mouse_down(
        clear_point,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        clear_point,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    draw(cx);
    let (value_after_clear, placement_after_clear, focused_after_clear) =
        cx.update(|window, app| {
            toolbar.read_with(app, |toolbar, cx| {
                (
                    toolbar.query.read(cx).value().to_string(),
                    toolbar.overlay_placement,
                    toolbar.query_focus_handle(cx).is_focused(window),
                )
            })
        });
    assert!(
        value_after_clear.is_empty(),
        "clicking inline clear button must empty query, got {value_after_clear:?}"
    );
    assert_eq!(
        placement_after_clear,
        super::SearchOverlayPlacement::TopRight,
        "inline clear must reset BottomRight placement back to TopRight"
    );
    assert!(
        focused_after_clear,
        "inline clear must keep focus in query input"
    );

    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
            });
        });
    });
    cx.run_until_parked();
    let composing_before = cx.update(|_, app| {
        toolbar.read_with(app, |toolbar, cx| {
            (
                toolbar.observed_composition,
                toolbar.query.read(cx).is_composing(),
            )
        })
    });
    assert_eq!(composing_before, (true, true));

    cx.update(|window, app| {
        toolbar.update(app, |toolbar, cx| {
            toolbar.query.update(cx, |input, cx| {
                input.unmark_text(window, cx);
            });
        });
    });
    cx.run_until_parked();
    let composing_after = cx.update(|_, app| {
        toolbar.read_with(app, |toolbar, cx| {
            (
                toolbar.observed_composition,
                toolbar.query.read(cx).is_composing(),
            )
        })
    });
    assert_eq!(
        composing_after,
        (false, false),
        "unmark_text must notify observers so toolbar immediately leaves composing state"
    );
}
