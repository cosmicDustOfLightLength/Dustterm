
use gpui_kit::{
    AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window,
    base::{FocusTrapElement as _, Root, active_focus_trap},
    div, px,
};

#[derive(Clone, Copy)]
enum FocusFixtureKind {
    ForwardDuplicate,
    BackwardDuplicate,
    NoTabStopsInside,
}

struct FocusFixture {
    kind: FocusFixtureKind,
    trap: FocusHandle,
    repeated: FocusHandle,
    other: FocusHandle,
}

impl Render for FocusFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let first = div()
            .id("focus-repeat-first")
            .size(px(20.))
            .track_focus(&self.repeated);
        let second = div()
            .id("focus-repeat-second")
            .size(px(20.))
            .track_focus(&self.repeated);
        let other = div()
            .id("focus-other")
            .size(px(20.))
            .track_focus(&self.other);
        let trap = div()
            .size(px(20.))
            .focus_trap("focus-empty-trap", &self.trap);
        let content = div().size_full().flex();
        match self.kind {
            FocusFixtureKind::ForwardDuplicate => {
                content.child(first).child(trap).child(other).child(second)
            }
            FocusFixtureKind::BackwardDuplicate => {
                content.child(other).child(trap).child(first).child(second)
            }
            FocusFixtureKind::NoTabStopsInside => content.child(first).child(trap).child(other),
        }
    }
}

fn fixture(
    app: &mut TestAppContext,
    kind: FocusFixtureKind,
) -> (
    FocusHandle,
    FocusHandle,
    FocusHandle,
    &mut VisualTestContext,
) {
    app.update(crate::init);
    let trap = app.update(|cx| cx.focus_handle());
    let repeated = app.update(|cx| cx.focus_handle().tab_stop(true));
    let other = app.update(|cx| cx.focus_handle().tab_stop(true));
    let fixture_trap = trap.clone();
    let fixture_repeated = repeated.clone();
    let fixture_other = other.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let view = cx.new(|_| FocusFixture {
            kind,
            trap: fixture_trap,
            repeated: fixture_repeated,
            other: fixture_other,
        });
        Root::new(view, window, cx)
    });
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        trap.focus(window, cx);
        assert_eq!(active_focus_trap(window, cx), Some(trap.clone()));
    });
    (trap, repeated, other, visual)
}

fn assert_duplicate_cycle_recovers(app: &mut TestAppContext, kind: FocusFixtureKind, key: &str) {
    let (trap, repeated, other, visual) = fixture(app, kind);
    visual.update(|window, cx| {
        let step = |window: &mut Window, cx: &mut gpui_kit::App| match kind {
            FocusFixtureKind::ForwardDuplicate => window.focus_next(cx),
            FocusFixtureKind::BackwardDuplicate => window.focus_prev(cx),
            FocusFixtureKind::NoTabStopsInside => unreachable!(),
        };
        step(window, cx);
        assert!(other.is_focused(window));
        step(window, cx);
        assert!(repeated.is_focused(window));
        step(window, cx);
        assert!(repeated.is_focused(window));
        trap.focus(window, cx);
        assert_eq!(active_focus_trap(window, cx), Some(trap.clone()));
    });
    visual.simulate_keystrokes(key);
    assert!(visual.update(|window, _| trap.is_focused(window)));
}

#[gpui_kit::test]
fn focus_trap_forward_duplicate_handle_recovers(app: &mut TestAppContext) {
    assert_duplicate_cycle_recovers(app, FocusFixtureKind::ForwardDuplicate, "tab");
}

#[gpui_kit::test]
fn focus_trap_backward_duplicate_handle_recovers(app: &mut TestAppContext) {
    assert_duplicate_cycle_recovers(app, FocusFixtureKind::BackwardDuplicate, "shift-tab");
}

#[gpui_kit::test]
fn focus_trap_without_tab_stops_restores_entry(app: &mut TestAppContext) {
    let (trap, _, _, visual) = fixture(app, FocusFixtureKind::NoTabStopsInside);
    for key in ["tab", "shift-tab"] {
        visual.simulate_keystrokes(key);
        assert!(
            visual.update(|window, _| trap.is_focused(window)),
            "{key} must preserve the trap entry focus"
        );
    }
}

/// Whether a menu of the component library is on screen.
pub(crate) fn popup_menu_open(visual: &mut gpui_kit::VisualTestContext) -> bool {
    visual.update(|window, _| {
        gpui_kit::base::test_support::find(window, &[], &"popup-menu".into()).is_some()
    })
}
