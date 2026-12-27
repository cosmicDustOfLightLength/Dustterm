//! Built-in tools borrow what the host already owns.

use std::time::Instant;

use gpui_kit::{AnyView, AnyWeakView, App, Window};
use dustterm_application::{AppError, AppResult, preferences::ToolRailToolId};

use super::{ToolCloseFuture, ToolContext, ToolFactory, ToolInstance, ToolPresentation, ToolScope};

pub(super) struct BuiltinToolFactory {
    pub(super) tool: ToolRailToolId,
    pub(super) scope: ToolScope,
    pub(super) presentation: ToolPresentation,
    pub(super) view: Option<AnyWeakView>,
}

impl ToolFactory for BuiltinToolFactory {
    fn tool_id(&self) -> &str {
        self.tool.as_str()
    }

    fn presentation(&self) -> ToolPresentation {
        self.presentation.clone()
    }

    fn scope(&self) -> ToolScope {
        self.scope
    }

    fn create(
        &self,
        _context: &ToolContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> AppResult<Box<dyn ToolInstance>> {
        let view = self
            .view
            .as_ref()
            .and_then(AnyWeakView::upgrade)
            .ok_or_else(|| AppError::not_found("The built-in tool service is not ready"))?;
        Ok(Box::new(BuiltinToolInstance { view }))
    }
}

struct BuiltinToolInstance {
    view: AnyView,
}

impl ToolInstance for BuiltinToolInstance {
    fn view(&self) -> AnyView {
        self.view.clone()
    }

    fn begin_close(&mut self, _deadline: Instant, _cx: &mut App) -> AppResult<ToolCloseFuture> {
        Ok(Box::pin(async { Ok(()) }))
    }
}
