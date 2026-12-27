
use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, IntoElement, MouseButton, Render,
    TestAppContext, VisualTestContext, Window, div, prelude::*, px, size,
};
use dustterm_application::sessions::ShellEditingUnavailableReason;
use dustterm_domain::commands::{
    CommandSuggestionActivation, CommandSuggestionCandidate, CommandSuggestionReplacementRange,
    CommandSuggestionSensitivity, SuggestionPresentation, SuggestionProviderKind,
};

use super::{
    MenuSelection, TerminalCommandSuggestionMenu, TerminalCommandSuggestionMenuEvent,
    TerminalCommandSuggestionMenuKey, TerminalSuggestionMenuProjection,
    TerminalSuggestionQueryState, bounded_tooltip_text, candidate_description,
    suggestion_tooltip_max_size,
};

struct MenuEventObserver {
    _subscription: gpui_kit::Subscription,
}

struct MenuFocusHost {
    terminal: FocusHandle,
    menu: Entity<TerminalCommandSuggestionMenu>,
}

impl Render for MenuFocusHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.terminal)
            .child(self.menu.clone())
    }
}

fn candidate(id: &str) -> CommandSuggestionCandidate {
    CommandSuggestionCandidate {
        id: id.to_owned(),
        provider: SuggestionProviderKind::History,
        activation: CommandSuggestionActivation::Insert,
        display_text: id.to_owned(),
        replacement_text: id.to_owned(),
        replacement_range: CommandSuggestionReplacementRange { start: 0, end: 0 },
        suffix: String::new(),
        score: 1.0,
        sensitivity: CommandSuggestionSensitivity::Normal,
        description: None,
        source_explanation: None,
        merged_source_explanations: Vec::new(),
        source_id: None,
        allowed_presentations: vec![SuggestionPresentation::Menu],
        accept_boundaries: Vec::new(),
        context_key: None,
    }
}

#[test]
fn redundant_history_description_is_hidden_without_discarding_context() {
    let mut item = candidate("git");
    item.description = Some(" Command history ".into());
    assert_eq!(candidate_description(&item), None);
    item.description = Some("Test text".into());
    assert_eq!(candidate_description(&item), Some("Test text"));
    item.provider = SuggestionProviderKind::Spec;
    item.description = Some("Command history".into());
    assert_eq!(candidate_description(&item), Some("Command history"));
}

#[test]
fn tooltip_preview_is_unicode_safe_and_bounded() {
    assert_eq!(bounded_tooltip_text("\u{4e2d}\u{6587}"), "\u{4e2d}\u{6587}");
    let preview = bounded_tooltip_text(&"Medium".repeat(513));
    assert_eq!(preview.chars().count(), 513);
    assert!(preview.ends_with('…'));
}

#[test]
fn tooltip_size_respects_window_and_interface_scale() {
    let normal = suggestion_tooltip_max_size(size(px(800.), px(600.)), px(16.));
    let enlarged = suggestion_tooltip_max_size(size(px(800.), px(600.)), px(24.));
    assert_eq!(normal, size(px(360.), px(160.)));
    assert_eq!(enlarged, size(px(540.), px(240.)));

    let narrow = suggestion_tooltip_max_size(size(px(220.), px(150.)), px(24.));
    assert_eq!(narrow, size(px(172.), px(102.)));
}

#[test]
fn same_generation_preserves_selected_candidate_by_id() {
    let mut selection = MenuSelection::default();
    selection.reconcile(
        7,
        &[candidate("first"), candidate("second")],
        &["first".into(), "second".into()],
    );
    assert!(selection.select(7, 1));

    selection.reconcile(
        7,
        &[candidate("second"), candidate("first")],
        &["second".into(), "first".into()],
    );

    assert_eq!(selection.selected_id(), Some("second"));
}

#[test]
fn new_generation_resets_highlight_to_first_candidate() {
    let mut selection = MenuSelection::default();
    selection.reconcile(
        7,
        &[candidate("first"), candidate("second")],
        &["first".into(), "second".into()],
    );
    assert!(selection.select(7, 1));

    selection.reconcile(
        8,
        &[candidate("new-first"), candidate("new-second")],
        &["new-first".into(), "new-second".into()],
    );

    assert_eq!(selection.selected_id(), Some("new-first"));
}

#[test]
fn navigation_wraps_and_empty_candidates_remain_unselected() {
    let mut selection = MenuSelection::default();
    selection.reconcile(
        7,
        &[candidate("first"), candidate("second")],
        &["first".into(), "second".into()],
    );

    assert!(selection.move_by(-1));
    assert_eq!(selection.selected_id(), Some("second"));
    assert!(selection.move_by(1));
    assert_eq!(selection.selected_id(), Some("first"));

    selection.reconcile(8, &[], &[]);
    assert!(!selection.move_by(1));
    assert_eq!(selection.selected_id(), None);
}

#[test]
fn same_generation_preserves_selection_when_provider_changes() {
    let mut selection = MenuSelection::default();
    selection.reconcile(
        7,
        &[candidate("old"), candidate("other")],
        &["same-suffix".into(), "other".into()],
    );
    assert!(selection.select(7, 0));
    selection.reconcile(
        7,
        &[candidate("other"), candidate("new")],
        &["other".into(), "same-suffix".into()],
    );
    assert_eq!(selection.selected_id(), Some("new"));
}

#[test]
fn same_id_with_changed_append_content_clears_explicit_selection() {
    let mut selection = MenuSelection::default();
    selection.reconcile(7, &[candidate("same-id")], &["append:before".into()]);
    assert!(selection.select(7, 0));

    selection.reconcile(7, &[candidate("same-id")], &["append:after".into()]);

    assert_eq!(selection.selected_id(), None);
    assert!(selection.move_by(1));
    assert_eq!(selection.selected_id(), Some("same-id"));
}

#[test]
fn same_generation_eviction_clears_explicit_selection_until_navigation() {
    let mut selection = MenuSelection::default();
    let previous = (0..20)
        .map(|index| candidate(&format!("candidate-{index}")))
        .collect::<Vec<_>>();
    let previous_keys = previous
        .iter()
        .map(|item| item.id.clone())
        .collect::<Vec<_>>();
    selection.reconcile(7, &previous, &previous_keys);
    assert!(selection.select(7, 19));

    let mut next = vec![candidate("new-high-score")];
    next.extend(previous.into_iter().take(19));
    let next_keys = next.iter().map(|item| item.id.clone()).collect::<Vec<_>>();
    selection.reconcile(7, &next, &next_keys);
    assert_eq!(selection.selected_id(), None);

    selection.reconcile(7, &next, &next_keys);
    assert_eq!(selection.selected_id(), None);
    assert!(selection.move_by(1));
    assert_eq!(selection.selected_id(), Some("new-high-score"));
}

#[test]
fn same_generation_replaces_default_selection_when_untouched_candidate_disappears() {
    let mut selection = MenuSelection::default();
    selection.reconcile(7, &[candidate("first")], &["first".into()]);
    selection.reconcile(7, &[candidate("replacement")], &["replacement".into()]);
    assert_eq!(selection.selected_id(), Some("replacement"));
}

fn menu_projection(
    generation: u64,
    candidates: Vec<CommandSuggestionCandidate>,
) -> TerminalSuggestionMenuProjection {
    let keys = candidates
        .iter()
        .map(|candidate| candidate.id.clone())
        .collect::<Vec<_>>();
    TerminalSuggestionMenuProjection {
        request_generation: generation,
        state: TerminalSuggestionQueryState::Ready,
        partial_accept: false,
        candidates: Arc::from(candidates),
        selection_keys: Arc::from(keys),
        partial_failure: false,
    }
}

fn draw_menu(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn assert_selection_visible(
    menu: &Entity<TerminalCommandSuggestionMenu>,
    visual: &mut VisualTestContext,
) {
    draw_menu(visual);
    visual.update(|_, cx| {
        let menu = menu.read(cx);
        let viewport = menu.scroll_handle.bounds();
        let row = menu
            .scroll_handle
            .bounds_for_item(menu.selection.selected_index.expect("a row is selected"))
            .expect("selected row has been laid out");
        let offset = menu.scroll_handle.offset().y;
        assert!(viewport.size.height > px(0.));
        assert!(row.top() + offset >= viewport.top() - px(1.));
        assert!(row.bottom() + offset <= viewport.bottom() + px(1.));
    });
}

#[gpui_kit::test]
fn empty_and_pending_states_release_navigation_but_keep_enter_and_escape(app: &mut TestAppContext) {
    app.update(crate::init);
    let initial = menu_projection(7, Vec::new());
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            for state in [
                TerminalSuggestionQueryState::Loading,
                TerminalSuggestionQueryState::Empty,
                TerminalSuggestionQueryState::Failed,
                TerminalSuggestionQueryState::Ready,
            ] {
                let mut projection = menu_projection(7, Vec::new());
                projection.state = state;
                menu.set_projection(projection, cx);
                assert!(!menu.handle_key(TerminalCommandSuggestionMenuKey::Up, cx));
                assert!(!menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx));
                assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Enter, cx));
                assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Escape, cx));
            }
            menu.set_projection(menu_projection(8, vec![candidate("first")]), cx);
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Up, cx));
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx));
        });
    });
}

#[gpui_kit::test]
fn keyboard_selection_remains_visible_after_navigation_and_reordering(app: &mut TestAppContext) {
    app.update(crate::init);
    let mut candidates = (0..20)
        .map(|index| candidate(&format!("candidate-{index}")))
        .collect::<Vec<_>>();
    for (index, candidate) in candidates.iter_mut().enumerate() {
        if index % 3 == 0 {
            candidate.description =
                Some("A longer description gives this candidate a second line".into());
        }
    }
    let initial = menu_projection(7, candidates.clone());
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    visual.simulate_resize(size(px(360.), px(260.)));
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    assert_selection_visible(&menu, visual);

    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            for _ in 0..12 {
                assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx));
            }
        })
    });
    assert_selection_visible(&menu, visual);
    visual.update(|_, cx| assert_eq!(menu.read(cx).selection.selected_id(), Some("candidate-12")));

    candidates.reverse();
    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            menu.set_projection(menu_projection(7, candidates.clone()), cx)
        })
    });
    assert_selection_visible(&menu, visual);
    visual.update(|_, cx| assert_eq!(menu.read(cx).selection.selected_id(), Some("candidate-12")));

    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            menu.set_projection(menu_projection(8, candidates), cx);
            menu.handle_key(TerminalCommandSuggestionMenuKey::Up, cx);
        })
    });
    assert_selection_visible(&menu, visual);
    visual.update(|_, cx| assert_eq!(menu.read(cx).selection.selected_index, Some(19)));
    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx);
        })
    });
    assert_selection_visible(&menu, visual);
    visual.update(|_, cx| assert_eq!(menu.read(cx).selection.selected_index, Some(0)));
}

#[gpui_kit::test]
fn enter_after_selected_candidate_eviction_waits_for_new_selection(app: &mut TestAppContext) {
    app.update(crate::init);
    let previous = (0..20)
        .map(|index| candidate(&format!("candidate-{index}")))
        .collect::<Vec<_>>();
    let initial = menu_projection(7, previous.clone());
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|_, cx| {
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });

    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Up, cx));
            assert_eq!(menu.selection.selected_id(), Some("candidate-19"));
            let mut next = vec![candidate("new-high-score")];
            next.extend(previous.into_iter().take(19));
            menu.set_projection(menu_projection(7, next), cx);
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Enter, cx));
        })
    });
    visual.run_until_parked();
    assert!(events.borrow().is_empty());

    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx));
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Enter, cx));
        })
    });
    visual.run_until_parked();
    assert_eq!(
        events.borrow().as_slice(),
        &[TerminalCommandSuggestionMenuEvent::Accept {
            request_generation: 7,
            candidate_id: "new-high-score".into(),
            partial_accept: false,
        }],
    );
}

#[gpui_kit::test]
fn reorder_between_pointer_down_and_up_does_not_accept_another_candidate(app: &mut TestAppContext) {
    app.update(crate::init);
    let initial = menu_projection(7, vec![candidate("first"), candidate("second")]);
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    visual.simulate_resize(size(px(360.), px(320.)));
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|_, cx| {
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });
    draw_menu(visual);
    let position = visual.update(|_, cx| {
        let menu = menu.read(cx);
        let row = menu
            .scroll_handle
            .bounds_for_item(0)
            .expect("first row laid out");
        row.center() + menu.scroll_handle.offset()
    });
    visual.simulate_mouse_move(position, None, Default::default());
    visual.simulate_mouse_down(position, MouseButton::Left, Default::default());
    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            menu.set_projection(
                menu_projection(7, vec![candidate("second"), candidate("first")]),
                cx,
            );
        })
    });
    draw_menu(visual);
    visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
    visual.run_until_parked();
    assert!(
        events.borrow().is_empty(),
        "a reordered row must not activate"
    );

    draw_menu(visual);
    visual.simulate_mouse_move(position, None, Default::default());
    visual.simulate_click(position, Default::default());
    visual.run_until_parked();
    assert_eq!(
        events.borrow().as_slice(),
        &[TerminalCommandSuggestionMenuEvent::Accept {
            request_generation: 7,
            candidate_id: "second".into(),
            partial_accept: false,
        }],
    );
}

#[gpui_kit::test]
fn changed_append_or_generation_cancels_inflight_pointer_click(app: &mut TestAppContext) {
    app.update(crate::init);
    let projection = |generation, replacement: &str| {
        let mut item = candidate("same-id");
        item.display_text = replacement.into();
        item.replacement_text = replacement.into();
        let mut projection = menu_projection(generation, vec![item]);
        projection.selection_keys = Arc::from(vec![format!("append:{replacement}")]);
        projection
    };
    let initial = projection(7, "before");
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    visual.simulate_resize(size(px(360.), px(320.)));
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|_, cx| {
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });
    draw_menu(visual);
    let position = visual.update(|_, cx| {
        let menu = menu.read(cx);
        let row = menu.scroll_handle.bounds_for_item(0).expect("row laid out");
        row.center() + menu.scroll_handle.offset()
    });

    for next in [projection(7, "after"), projection(8, "after")] {
        visual.simulate_mouse_move(position, None, Default::default());
        visual.simulate_mouse_down(position, MouseButton::Left, Default::default());
        visual.update(|_, cx| menu.update(cx, |menu, cx| menu.set_projection(next, cx)));
        draw_menu(visual);
        visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
        visual.run_until_parked();
        assert!(
            events.borrow().is_empty(),
            "a stale click must not activate"
        );
    }

    draw_menu(visual);
    visual.simulate_mouse_move(position, None, Default::default());
    visual.simulate_click(position, Default::default());
    visual.run_until_parked();
    assert_eq!(
        events.borrow().as_slice(),
        &[TerminalCommandSuggestionMenuEvent::Accept {
            request_generation: 8,
            candidate_id: "same-id".into(),
            partial_accept: false,
        }],
    );
}

#[gpui_kit::test]
fn partial_failure_retry_remains_visible_and_clickable_with_many_candidates(
    app: &mut TestAppContext,
) {
    app.update(crate::init);
    let candidates = (0..20)
        .map(|index| candidate(&format!("candidate-{index}")))
        .collect();
    let mut initial = menu_projection(7, candidates);
    initial.partial_failure = true;
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    visual.simulate_resize(size(px(360.), px(320.)));
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|_, cx| {
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });
    draw_menu(visual);
    let retry_bounds = visual.update(|window, _| {
        let menu_bounds = window
            .debug_selector_bounds("terminal-command-suggestion-menu")
            .expect("menu bounds available");
        let retry = gpui_kit::base::test_support::find(
            window,
            &[],
            &"suggestion-menu-retry-partial".into(),
        )
        .expect("retry button observed");
        assert!(retry.visible(), "retry must be visible");
        let bounds = retry.bounds();
        assert!(bounds.top() >= menu_bounds.top());
        assert!(
            bounds.bottom() <= menu_bounds.bottom(),
            "retry must not be clipped"
        );
        bounds
    });
    visual.simulate_mouse_move(retry_bounds.center(), None, Default::default());
    visual.simulate_click(retry_bounds.center(), Default::default());
    visual.run_until_parked();
    assert_eq!(
        events.borrow().as_slice(),
        &[TerminalCommandSuggestionMenuEvent::Retry {
            request_generation: 7,
        }],
    );
}

#[gpui_kit::test]
fn narrow_menu_keeps_long_candidate_and_controls_inside_bounds(app: &mut TestAppContext) {
    app.update(crate::init);
    let mut first = candidate("long");
    first.provider = SuggestionProviderKind::RemoteCommand;
    first.display_text = "long-command-\u{4e2d}\u{6587}".repeat(180);
    first.description = Some("description_without_breaks_\u{4e2d}\u{6587}".repeat(100));
    let mut candidates = vec![first];
    candidates.extend((0..19).map(|index| candidate(&format!("candidate-{index}"))));
    let mut initial = menu_projection(7, candidates);
    initial.partial_failure = true;
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    let menu = slot.borrow_mut().take().expect("production menu mounted");

    for width in [220., 320.] {
        for scale in [1., 1.5] {
            visual.simulate_resize(size(px(width), px(260.)));
            visual.simulate_scale_factor_change(scale);
            draw_menu(visual);
            visual.update(|window, cx| {
                let bounds = |selector| {
                    window
                        .debug_selector_bounds(selector)
                        .expect("menu element laid out")
                };
                let menu_bounds = bounds("terminal-command-suggestion-menu");
                let row = bounds("suggestion-menu-candidate-0");
                let title = bounds("suggestion-menu-candidate-title-0");
                let provider = bounds("suggestion-menu-candidate-provider-0");
                let description = bounds("suggestion-menu-candidate-description-0");
                let close = gpui_kit::base::test_support::find(
                    window,
                    &[],
                    &"suggestion-menu-dismiss".into(),
                )
                .expect("close button available");
                let retry = gpui_kit::base::test_support::find(
                    window,
                    &[],
                    &"suggestion-menu-retry-partial".into(),
                )
                .expect("retry button available");
                let viewport = menu.read(cx).scroll_handle.bounds();
                let details = format!(
                    "width={width} scale={scale} window={:?} menu={menu_bounds:?} row={row:?} title={title:?} provider={provider:?} description={description:?} viewport={viewport:?} close={:?} retry={:?}",
                    window.viewport_size(),
                    close.bounds(),
                    retry.bounds(),
                );
                assert!(title.size.width > px(0.), "{details}");
                assert!(title.right() <= provider.left() + px(1.), "{details}");
                assert!(provider.right() <= row.right() + px(1.), "{details}");
                assert!(description.right() <= row.right() + px(1.), "{details}");
                assert!(viewport.size.height >= row.size.height, "{details}");
                assert!(close.visible() && retry.visible(), "{details}");
                assert!(close.bounds().right() <= menu_bounds.right(), "{details}");
                assert!(retry.bounds().right() <= menu_bounds.right(), "{details}");
                assert!(retry.bounds().bottom() <= menu_bounds.bottom(), "{details}");
                assert!(viewport.bottom() <= retry.bounds().top() + px(1.), "{details}");
            });
        }
    }
}

#[gpui_kit::test]
fn enlarged_interface_keeps_suggestion_actions_reachable(app: &mut TestAppContext) {
    app.update(crate::init);
    let candidates = (0..20)
        .map(|index| candidate(&format!("candidate-{index}")))
        .collect();
    let mut projection = menu_projection(7, candidates);
    projection.partial_failure = true;
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(projection));
        gpui_kit::base::Root::new(menu, window, cx)
    });
    visual.simulate_resize(size(px(360.), px(260.)));

    for rem in [16., 24.] {
        visual.update(|window, app| {
            gpui_kit::component::Theme::update(app, |theme| theme.font_size = px(rem));
            window.set_rem_size(px(rem));
        });
        draw_menu(visual);
        visual.update(|window, _| {
            let menu = window
                .debug_selector_bounds("terminal-command-suggestion-menu")
                .expect("menu visible");
            let close =
                gpui_kit::base::test_support::find(window, &[], &"suggestion-menu-dismiss".into())
                    .expect("close button available");
            let retry = gpui_kit::base::test_support::find(
                window,
                &[],
                &"suggestion-menu-retry-partial".into(),
            )
            .expect("retry button available");
            assert!(close.visible() && retry.visible(), "rem={rem}");
            assert!(close.bounds().bottom() <= menu.bottom(), "rem={rem}");
            assert!(retry.bounds().bottom() <= menu.bottom(), "rem={rem}");
        });
    }
}

#[gpui_kit::test]
fn pointer_actions_preserve_terminal_focus(app: &mut TestAppContext) {
    app.update(crate::init);
    let mut initial = menu_projection(7, vec![candidate("first")]);
    initial.partial_failure = true;
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        let host = cx.new(|cx| MenuFocusHost {
            terminal: cx.focus_handle(),
            menu,
        });
        *mounted.borrow_mut() = Some(host.clone());
        gpui_kit::base::Root::new(host, window, cx)
    });
    visual.simulate_resize(size(px(320.), px(260.)));
    let host = slot.borrow_mut().take().expect("focus host mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|window, cx| {
        let terminal = host.read(cx).terminal.clone();
        let menu = host.read(cx).menu.clone();
        window.focus(&terminal, cx);
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });
    draw_menu(visual);
    for (button, expected) in [
        (
            "suggestion-menu-retry-partial",
            TerminalCommandSuggestionMenuEvent::Retry {
                request_generation: 7,
            },
        ),
        (
            "suggestion-menu-dismiss",
            TerminalCommandSuggestionMenuEvent::Dismiss {
                request_generation: 7,
            },
        ),
    ] {
        let position = visual.update(|window, _| {
            gpui_kit::base::test_support::find(window, &[], &button.into())
                .expect("button available")
                .bounds()
                .center()
        });
        visual.simulate_mouse_move(position, None, Default::default());
        visual.simulate_click(position, Default::default());
        visual.run_until_parked();
        assert_eq!(events.borrow().last(), Some(&expected));
        visual.update(|window, cx| {
            assert!(host.read(cx).terminal.is_focused(window));
        });
    }

    visual.update(|_, cx| {
        let menu = host.read(cx).menu.clone();
        menu.update(cx, |menu, cx| {
            let mut failed = menu_projection(8, Vec::new());
            failed.state = TerminalSuggestionQueryState::Failed;
            menu.set_projection(failed, cx);
        });
    });
    visual.simulate_resize(size(px(220.), px(260.)));
    draw_menu(visual);
    let position = visual.update(|window, _| {
        let menu_bounds = window
            .debug_selector_bounds("terminal-command-suggestion-menu")
            .expect("menu bounds available");
        let retry =
            gpui_kit::base::test_support::find(window, &[], &"suggestion-menu-retry".into())
                .expect("retry button available")
                .bounds();
        assert!(retry.right() <= menu_bounds.right());
        assert!(retry.bottom() <= menu_bounds.bottom());
        retry.center()
    });
    visual.simulate_mouse_move(position, None, Default::default());
    visual.simulate_click(position, Default::default());
    visual.run_until_parked();
    assert_eq!(
        events.borrow().last(),
        Some(&TerminalCommandSuggestionMenuEvent::Retry {
            request_generation: 8,
        })
    );
    visual.update(|window, cx| assert!(host.read(cx).terminal.is_focused(window)));
}

#[gpui_kit::test]
fn unavailable_reasons_do_not_offer_or_emit_retry(app: &mut TestAppContext) {
    app.update(crate::init);
    let initial = menu_projection(7, Vec::new());
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    visual.simulate_resize(size(px(360.), px(320.)));
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|_, cx| {
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });

    for reason in [
        ShellEditingUnavailableReason::Unsupported,
        ShellEditingUnavailableReason::IntegrationNotObserved,
        ShellEditingUnavailableReason::KeyBindingConflict,
        ShellEditingUnavailableReason::PromptNotReady,
        ShellEditingUnavailableReason::ProbeTimedOut,
        ShellEditingUnavailableReason::SessionChanged,
    ] {
        let mut projection = menu_projection(7, Vec::new());
        projection.state = TerminalSuggestionQueryState::Unavailable(reason);
        visual.update(|_, cx| {
            menu.update(cx, |menu, cx| {
                menu.set_projection(projection, cx);
                assert!(!menu.handle_key(TerminalCommandSuggestionMenuKey::Up, cx));
                assert!(!menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx));
                assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Enter, cx));
            })
        });
        draw_menu(visual);
        visual.update(|window, _| {
            assert!(
                window
                    .debug_selector_bounds("suggestion-menu-unavailable")
                    .is_some()
            );
            assert!(
                gpui_kit::base::test_support::find(window, &[], &"suggestion-menu-retry".into(),)
                    .is_none()
            );
        });
        assert!(events.borrow().is_empty());
    }
}

#[gpui_kit::test]
fn oversized_input_does_not_offer_or_emit_retry(app: &mut TestAppContext) {
    app.update(crate::init);
    let mut initial = menu_projection(7, Vec::new());
    initial.state = TerminalSuggestionQueryState::InputTooLong;
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let menu = cx.new(|_| TerminalCommandSuggestionMenu::new(initial));
        *mounted.borrow_mut() = Some(menu.clone());
        gpui_kit::base::Root::new(menu, window, cx)
    });
    let menu = slot.borrow_mut().take().expect("production menu mounted");
    let events = Rc::new(RefCell::new(Vec::new()));
    let _observer = visual.update(|_, cx| {
        let events = events.clone();
        cx.new(|cx| MenuEventObserver {
            _subscription: cx.subscribe(
                &menu,
                move |_: &mut MenuEventObserver,
                      _,
                      event: &TerminalCommandSuggestionMenuEvent,
                      _| {
                    events.borrow_mut().push(event.clone());
                },
            ),
        })
    });
    draw_menu(visual);
    visual.update(|window, cx| {
        assert!(
            window
                .debug_selector_bounds("suggestion-menu-input-too-long")
                .is_some()
        );
        assert!(
            gpui_kit::base::test_support::find(window, &[], &"suggestion-menu-retry".into())
                .is_none()
        );
        menu.update(cx, |menu, cx| {
            assert!(!menu.handle_key(TerminalCommandSuggestionMenuKey::Up, cx));
            assert!(!menu.handle_key(TerminalCommandSuggestionMenuKey::Down, cx));
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Enter, cx));
        });
    });
    visual.run_until_parked();
    assert!(events.borrow().is_empty());
    visual.update(|_, cx| {
        menu.update(cx, |menu, cx| {
            assert!(menu.handle_key(TerminalCommandSuggestionMenuKey::Escape, cx));
        });
    });
    visual.run_until_parked();
    assert_eq!(
        events.borrow().as_slice(),
        &[TerminalCommandSuggestionMenuEvent::Dismiss {
            request_generation: 7,
        }],
    );
}
