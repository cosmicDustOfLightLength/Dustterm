//! Opens and refreshes the line filter of a pane.

use std::time::{Duration, Instant};

use dustterm_domain::identity::{PaneId, SessionId};
use gpui_kit::{Context, Entity, Subscription, Task, Window, prelude::*};

use super::RootView;
use crate::features::terminal_filter::{TerminalFilter, TerminalFilterEvent};

const PAUSE: Duration = Duration::from_millis(100);
/// A long history takes time to look through; this leaves most of it to the terminal.
const REST: u32 = 4;
const MOST_LINES: usize = 5_000;

pub(super) struct PaneFilter {
    pub(super) view: Entity<TerminalFilter>,
    session: Option<SessionId>,
    _task: Task<()>,
    _subscription: Subscription,
}

impl RootView {
    pub(super) fn toggle_terminal_filter(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_filters.contains_key(&pane_id) {
            self.close_terminal_filter(&pane_id, window, cx);
            return;
        }
        let view = cx.new(|cx| TerminalFilter::new(window, cx));
        view.update(cx, |filter, cx| filter.focus(window, cx));
        let event_pane = pane_id.clone();
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |root, _, event: &TerminalFilterEvent, window, cx| match event {
                TerminalFilterEvent::Close => root.close_terminal_filter(&event_pane, window, cx),
                TerminalFilterEvent::FocusTerminal => {
                    root.focus_filtered_terminal(&event_pane, window, cx);
                }
            },
        );
        let task_pane = pane_id.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut pause = PAUSE;
            loop {
                cx.background_executor().timer(pause).await;
                pause = PAUSE;
                let Ok(search) = this.update(cx, |root, cx| root.wanted_filter(&task_pane, cx))
                else {
                    return;
                };
                let Some((view, binding, query, shown)) = search else {
                    continue;
                };
                let Ok((sessions, executor)) = this.update(cx, |root, _| {
                    (root.services.sessions.clone(), root.services.executor.clone())
                }) else {
                    return;
                };
                let started = Instant::now();
                let lines = executor
                    .run(move |_| async move {
                        sessions.filtered_lines(binding, query, MOST_LINES, shown).await
                    })
                    .await;
                if let Ok(Some(lines)) = lines {
                    pause = PAUSE.max(started.elapsed() * REST);
                    let _ = this.update(cx, |_, cx| {
                        view.update(cx, |filter, cx| filter.show(lines, cx));
                        cx.notify();
                    });
                }
            }
        });
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        let RootView { terminal_filters, workspace_runtime, .. } = self;
        terminal_filters.retain(|pane, _| workspace_runtime.pane(pane).is_some());
        self.terminal_filters.insert(
            pane_id,
            PaneFilter {
                view,
                session: None,
                _task: task,
                _subscription: subscription,
            },
        );
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn close_terminal_filter(
        &mut self,
        pane_id: &PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_filters.remove(pane_id);
        self.focus_filtered_terminal(pane_id, window, cx);
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn focus_filtered_terminal(
        &mut self,
        pane_id: &PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self
            .workspace_runtime
            .pane(pane_id)
            .map(|pane| pane.tab_id.clone());
        if let Some(tab_id) = tab_id {
            self.focus_workspace_pane(tab_id, pane_id.clone(), window, cx);
        }
    }

    /// Only a visible pane with a phrase is worth looking through.
    #[allow(clippy::type_complexity)]
    fn wanted_filter(
        &mut self,
        pane_id: &PaneId,
        cx: &mut Context<Self>,
    ) -> Option<(
        Entity<TerminalFilter>,
        dustterm_application::sessions::UiSessionBinding,
        String,
        Option<u64>,
    )> {
        let pane = self.workspace_runtime.pane(pane_id)?;
        let session = pane.session_id.clone()?;
        if !self.workspace_tab_is_visible(&pane.tab_id) {
            return None;
        }
        let binding = self.terminal_view_bindings.get(&session)?.clone();
        let filter = self.terminal_filters.get_mut(pane_id)?;
        let view = filter.view.clone();
        if filter.session.as_ref() != Some(&session) {
            filter.session = Some(session);
            view.update(cx, |filter, _| filter.forget_lines());
        }
        let (query, shown) = view.read(cx).wanted()?;
        Some((view, binding, query, shown))
    }
}
