//! Waits until content and tools are closed before quitting.

use std::{cell::RefCell, rc::Rc, time::Instant};

use gpui_kit::{App, Context, SharedString};
use dustterm_application::{AppError, AppResult};

use super::{QuitIntent, RootHostLifecycle, RootView};
use crate::panels::{
    content::{ContentCloseFuture, ContentCloseToken, ContentHost, ContentPhase},
    tools::{ToolPanels, ToolCloseToken, ToolPhase},
};

enum ResourceCloseToken {
    Content(ContentCloseToken),
    Tool(ToolCloseToken),
}

struct ResourceCloseBatch {
    intent: QuitIntent,
    deadline: Instant,
    remaining: usize,
    first_error: Option<SharedString>,
}

fn begin_resource_closes(
    contents: &mut ContentHost,
    tools: &mut ToolPanels,
    deadline: Instant,
    cx: &mut App,
) -> (
    Vec<(ResourceCloseToken, ContentCloseFuture)>,
    Option<SharedString>,
) {
    let mut jobs = Vec::new();
    let mut first_error = None;
    for scope in contents.scopes() {
        match contents.phase(&scope) {
            None | Some(ContentPhase::Closed) => {}
            Some(ContentPhase::Closing) => {
                first_error.get_or_insert_with(|| {
                    crate::locale::text(
                        "Content is still closing. Retry after the previous operation finishes.",
                    )
                });
            }
            Some(ContentPhase::Open | ContentPhase::CloseFailed) => {
                match contents.begin_close(&scope, deadline, cx) {
                    Ok((token, future)) => jobs.push((ResourceCloseToken::Content(token), future)),
                    Err(error) => {
                        first_error.get_or_insert_with(|| crate::locale::static_text(error.public_message()).to_owned().into());
                    }
                }
            }
        }
    }
    for (tool, context) in tools.all_instance_contexts() {
        match tools.phase(tool, &context) {
            None | Some(ToolPhase::Closed) => {}
            Some(ToolPhase::Closing) => {
                first_error.get_or_insert_with(|| {
                    crate::locale::text(
                        "A tool is still closing. Retry after the previous operation finishes.",
                    )
                });
            }
            Some(ToolPhase::Open | ToolPhase::CloseFailed) => {
                match tools.begin_close(tool, &context, deadline, cx) {
                    Ok((token, future)) => jobs.push((ResourceCloseToken::Tool(token), future)),
                    Err(error) => {
                        first_error.get_or_insert_with(|| crate::locale::static_text(error.public_message()).to_owned().into());
                    }
                }
            }
        }
    }
    (jobs, first_error)
}

fn complete_resource_close(
    contents: &mut ContentHost,
    tools: &mut ToolPanels,
    token: ResourceCloseToken,
    result: AppResult<()>,
) -> AppResult<()> {
    match token {
        ResourceCloseToken::Content(token) => contents.complete_close(token, result),
        ResourceCloseToken::Tool(token) => tools.complete_close(token, result),
    }
}

fn finalize_resource_closes(contents: &mut ContentHost, tools: &mut ToolPanels) -> AppResult<()> {
    let scopes = contents.scopes();
    let contexts = tools.all_instance_contexts();
    if scopes
        .iter()
        .any(|scope| contents.phase(scope) != Some(ContentPhase::Closed))
        || contexts
            .iter()
            .any(|(tool, context)| tools.phase(*tool, context) != Some(ToolPhase::Closed))
    {
        return Err(AppError::conflict("Not all open content has finished closing"));
    }
    for scope in scopes {
        contents.finalize_close(&scope)?;
    }
    for (tool, context) in contexts {
        tools.finalize_close(tool, &context)?;
    }
    Ok(())
}

impl RootView {
    pub(super) fn begin_content_shutdown(
        &mut self,
        intent: QuitIntent,
        deadline: Instant,
        cx: &mut Context<Self>,
    ) {
        self.host_lifecycle = RootHostLifecycle::Stopping;
        self.host_shutdown_requested = true;
        self.pending_quit_intent = None;
        self.quit_ready_intent = Some(intent.clone());
        let (jobs, first_error) =
            begin_resource_closes(&mut self.content_host, &mut self.tool_instances, deadline, cx);
        if jobs.is_empty() {
            self.finish_resource_closes(intent, deadline, first_error, cx);
            return;
        }
        let batch = Rc::new(RefCell::new(ResourceCloseBatch {
            intent,
            deadline,
            remaining: jobs.len(),
            first_error,
        }));
        for (token, future) in jobs {
            let batch = Rc::clone(&batch);
            let executor = self.services.executor.clone();
            cx.spawn(async move |this, cx| {
                let result = executor
                    .run(move |_| {
                        dustterm_application::executor::await_until(
                            deadline,
                            "Close open content",
                            future,
                        )
                    })
                    .await;
                let _ = this.update(cx, |root, cx| {
                    let result = complete_resource_close(
                        &mut root.content_host,
                        &mut root.tool_instances,
                        token,
                        result,
                    );
                    let finished = {
                        let mut batch = batch.borrow_mut();
                        if let Err(error) = result {
                            batch
                                .first_error
                                .get_or_insert_with(|| crate::locale::static_text(error.public_message()).to_owned().into());
                        }
                        batch.remaining -= 1;
                        (batch.remaining == 0).then(|| {
                            (
                                batch.intent.clone(),
                                batch.deadline,
                                batch.first_error.take(),
                            )
                        })
                    };
                    if let Some((intent, deadline, error)) = finished {
                        root.finish_resource_closes(intent, deadline, error, cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn finish_resource_closes(
        &mut self,
        intent: QuitIntent,
        deadline: Instant,
        error: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let error = error.or_else(|| {
            finalize_resource_closes(&mut self.content_host, &mut self.tool_instances)
                .err()
                .map(|error| crate::locale::static_text(error.public_message()).to_owned().into())
        });
        if let Some(error) = error {
            self.fail_content_shutdown(intent, error, cx);
            return;
        }
        self.failed_quit_intent = None;
        self.emit_quit_ready_event(intent, deadline, cx);
    }

    pub(super) fn fail_content_shutdown(
        &mut self,
        intent: QuitIntent,
        message: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.pending_quit_intent = None;
        self.quit_ready_emitted = false;
        self.quit_ready_intent = None;
        self.failed_quit_intent = Some(intent);
        self.host_lifecycle = RootHostLifecycle::StopFailed;
        self.host_shutdown_requested = true;
        self.host_failure_message = Some(message.clone());
        self.status = Some(message);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/content_shutdown.rs"]
mod tests;
