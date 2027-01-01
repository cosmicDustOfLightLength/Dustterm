//! Shows content that could not be restored; a retry keeps the same tab.

use super::*;

impl RootView {
    pub(super) fn render_content_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let scope = self.active_content_scope.clone();
        if let Some(view) = scope
            .as_ref()
            .filter(|scope| self.content_is_ready(scope))
            .and_then(|scope| {
                self.content_host
                    .view_for_mount(scope, self.content_window_active)
            })
        {
            return view.into_any_element();
        }
        let message = scope
            .as_ref()
            .and_then(|scope| self.content_failures.get(scope))
            .cloned()
            .unwrap_or_else(|| {
                crate::locale::text(
                    "The content provider is unavailable. Its saved state is preserved.",
                )
            });
        let retry_scope = scope.filter(|scope| {
            use crate::panels::content::ContentPhase;
            if matches!(
                self.content_host.phase(scope),
                Some(ContentPhase::Closing | ContentPhase::Closed)
            ) {
                return false;
            }
            let content_id = self.workspace_controller.as_ref().and_then(|controller| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .find_map(|tab| match tab {
                        WorkspaceSessionTab::Extension { id, content_id, .. } if id == scope => {
                            Some(content_id.as_str())
                        }
                        _ => None,
                    })
            });
            content_id.is_some_and(|id| self.content_host.is_registered(id))
        });
        div()
            .id("content-recovery")
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .child(div().max_w(px(560.)).child(crate::locale::text(message)))
            .children(retry_scope.map(|scope| {
                gpui_kit::component::button::Button::new("retry-content")
                    .icon(gpui_kit::assets::IconName::RefreshCw)
                    .label(crate::locale::text("Retry"))
                    .on_click(cx.listener(move |root, _, window, cx| {
                        if !root.host_shutdown_requested
                            && !root.tool_panel_overlay_focus_is_blocked(window, cx)
                            && root.active_content_scope.as_ref() == Some(&scope)
                        {
                            root.activate_workspace_tab_surface(&scope, true, window, cx);
                            cx.notify();
                        }
                    }))
            }))
            .into_any_element()
    }
}
