//! Search bar that floats over the terminal.

use gpui_kit::{AnyElement, Context, Entity, div, prelude::*, px};
use dustterm_domain::identity::SessionId;

use crate::{
    features::terminal_tools::{SearchOverlayPlacement, TerminalSearchToolbar},
    terminal_metrics::TerminalMetrics,
};

use super::{
    RootView,
    terminal_tools_runtime::{TerminalToolsRequestKind, resolve_owner},
};

const OVERLAY_EDGE_GAP: f32 = 8.0;
const OVERLAY_MAX_WIDTH: f32 = 440.0;

impl RootView {
    pub(super) fn suspend_terminal_search(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        let sources = self
            .workspace_tools
            .get(session_id)
            .cloned()
            .into_iter()
            .collect::<Vec<_>>();
        for source in sources {
            if let Some(owner) = resolve_owner(self, &source, session_id, cx) {
                self.terminal_tools_runtime
                    .cancel(&owner, TerminalToolsRequestKind::Search);
            }
            source.update(cx, |tools, cx| {
                tools.set_search_suspended(true, cx);
            });
        }
    }

    pub(super) fn reconcile_workspace_search_visibility(&mut self, cx: &mut Context<Self>) {
        let sources = self
            .workspace_tools
            .iter()
            .map(|(session_id, source)| {
                let visible = self.terminal_view_bindings.contains_key(session_id)
                    && self
                        .workspace_runtime
                        .pane_for_session(session_id)
                        .and_then(|pane_id| self.workspace_runtime.pane(pane_id))
                        .is_some_and(|pane| self.workspace_tab_is_visible(&pane.tab_id));
                (session_id.clone(), source.clone(), visible)
            })
            .collect::<Vec<_>>();
        for (session_id, source, visible) in sources {
            if !visible && let Some(owner) = resolve_owner(self, &source, &session_id, cx) {
                self.terminal_tools_runtime
                    .cancel(&owner, TerminalToolsRequestKind::Search);
            }
            source.update(cx, |tools, cx| {
                tools.set_search_suspended(!visible, cx);
            });
        }
    }
}

pub(crate) fn terminal_search_overlay_element(
    search: Entity<TerminalSearchToolbar>,
    placement: SearchOverlayPlacement,
    metrics: &TerminalMetrics,
) -> AnyElement {
    let line_height = metrics.line_height;
    let terminal_inset = metrics.inset;
    let measured_search = search.clone();

    div()
        .on_children_prepainted(move |children, _, app| {
            let Some(bounds) = children.first() else {
                return;
            };
            let safe_top_rows =
                measured_safe_top_rows(bounds.size.height.as_f32(), line_height, terminal_inset);
            measured_search.update(app, |search, cx| {
                search.set_overlay_metrics(bounds.size.width, safe_top_rows, cx);
            });
        })
        .id("terminal-search-overlay-positioner")
        .absolute()
        .left(px(OVERLAY_EDGE_GAP))
        .right(px(OVERLAY_EDGE_GAP))
        .when(placement == SearchOverlayPlacement::TopRight, |element| {
            element.top(px(OVERLAY_EDGE_GAP))
        })
        .when(
            placement == SearchOverlayPlacement::BottomRight,
            |element| element.bottom(px(OVERLAY_EDGE_GAP)),
        )
        .flex()
        .justify_end()
        .items_start()
        .child(
            div()
                .id("terminal-search-overlay-card-bounds")
                .debug_selector(|| "terminal-search-overlay-card-bounds".to_owned())
                .w_full()
                .max_w(px(OVERLAY_MAX_WIDTH))
                .min_w(px(0.))
                .child(search),
        )
        .into_any_element()
}

fn measured_safe_top_rows(overlay_height: f32, line_height: f32, terminal_inset: f32) -> u16 {
    if !overlay_height.is_finite()
        || !line_height.is_finite()
        || !terminal_inset.is_finite()
        || overlay_height < 0.0
        || line_height <= 0.0
        || terminal_inset < 0.0
    {
        return 0;
    }

    let covered_height = (OVERLAY_EDGE_GAP + overlay_height - terminal_inset).max(0.0);
    (covered_height / line_height)
        .ceil()
        .clamp(0.0, f32::from(u16::MAX)) as u16
}

#[cfg(test)]
#[path = "../../tests/unit/root_terminal_search_overlay.rs"]
mod tests;
