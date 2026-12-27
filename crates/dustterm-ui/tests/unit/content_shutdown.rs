
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::executor::block_on;
use gpui_kit::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, TestAppContext, Window, div,
};
use dustterm_application::{
    AppError, AppResult,
};
use dustterm_domain::identity::TabId;

use super::{ResourceCloseToken, begin_resource_closes, complete_resource_close, finalize_resource_closes};
use crate::panels::{
    content::{
        ContentCloseFuture, ContentFactory, ContentHost, ContentInstance,
        ContentPhase, ContentSavedState,
    },
    tools::ToolPanels,
};

struct FixtureView;

impl Render for FixtureView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

struct FixtureContentFactory {
    deadlines: Arc<Mutex<Vec<Instant>>>,
}

impl ContentFactory for FixtureContentFactory {
    fn content_id(&self) -> &str {
        "fixture.content"
    }

    fn create(
        &self,
        _: &TabId,
        _: Option<&ContentSavedState>,
        _: &mut Window,
        cx: &mut App,
    ) -> AppResult<Box<dyn ContentInstance>> {
        Ok(Box::new(FixtureContent {
            view: cx.new(|_| FixtureView),
            deadlines: self.deadlines.clone(),
        }))
    }
}

struct FixtureContent {
    view: Entity<FixtureView>,
    deadlines: Arc<Mutex<Vec<Instant>>>,
}

impl ContentInstance for FixtureContent {
    fn view(&self) -> AnyView {
        self.view.clone().into()
    }

    fn snapshot(&self, _: &App) -> AppResult<ContentSavedState> {
        Ok(ContentSavedState {
            version: 1,
            value: serde_json::Value::Null,
        })
    }

    fn begin_close(&mut self, deadline: Instant, _: &mut App) -> AppResult<ContentCloseFuture> {
        self.deadlines.lock().unwrap().push(deadline);
        Ok(Box::pin(async { Ok(()) }))
    }
}

#[gpui_kit::test]
fn shutdown_retains_all_owners_until_failed_instances_are_retried(app: &mut TestAppContext) {
    let deadlines = Arc::new(Mutex::new(Vec::new()));
    let (_, visual) = app.add_window_view(|_, _| FixtureView);
    visual.update(|window, cx| {
        let mut contents = ContentHost::default();
        contents
            .register(Arc::new(FixtureContentFactory {
                deadlines: deadlines.clone(),
            }))
            .unwrap();
        let first = TabId::parse("fixture-first").unwrap();
        let second = TabId::parse("fixture-content").unwrap();
        for scope in [first.clone(), second.clone()] {
            contents
                .open(scope, "fixture.content", None, window, cx)
                .unwrap();
        }
        let mut tools = ToolPanels::default();
        let first_deadline = Instant::now() + Duration::from_secs(5);
        let (jobs, error) = begin_resource_closes(&mut contents, &mut tools, first_deadline, cx);
        assert!(error.is_none());
        assert_eq!(jobs.len(), 2);
        assert!(
            deadlines
                .lock()
                .unwrap()
                .iter()
                .all(|value| *value == first_deadline)
        );
        let mut timed_out = false;
        for (token, future) in jobs {
            let should_timeout = !timed_out && matches!(&token, ResourceCloseToken::Content(_));
            let result = if should_timeout {
                timed_out = true;
                Err(AppError::Timeout {
                    operation: "fixture timeout",
                })
            } else {
                block_on(future)
            };
            let result = complete_resource_close(&mut contents, &mut tools, token, result);
            assert_eq!(result.is_err(), should_timeout);
        }
        assert!(timed_out);
        assert_eq!(
            [&first, &second]
                .iter()
                .filter(|scope| contents.phase(scope) == Some(ContentPhase::CloseFailed))
                .count(),
            1,
        );
        assert_eq!(
            [&first, &second]
                .iter()
                .filter(|scope| contents.phase(scope) == Some(ContentPhase::Closed))
                .count(),
            1,
        );
        assert!(finalize_resource_closes(&mut contents, &mut tools).is_err());
        assert_eq!(contents.scopes().len(), 2);

        let retry_deadline = Instant::now() + Duration::from_secs(10);
        let (jobs, error) = begin_resource_closes(&mut contents, &mut tools, retry_deadline, cx);
        assert!(error.is_none());
        assert_eq!(jobs.len(), 1);
        for (token, future) in jobs {
            complete_resource_close(&mut contents, &mut tools, token, block_on(future)).unwrap();
        }
        let recorded = deadlines.lock().unwrap().clone();
        assert_eq!(recorded.len(), 3);
        assert!(recorded[2..].iter().all(|value| *value == retry_deadline));
        finalize_resource_closes(&mut contents, &mut tools).unwrap();
        assert!(contents.scopes().is_empty());
    });
}

#[test]
fn pending_close_returns_timeout_at_the_given_deadline() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let future: ContentCloseFuture = Box::pin(std::future::pending());
    let result = runtime.block_on(dustterm_application::executor::await_until(
        Instant::now(),
        "fixture timeout",
        future,
    ));
    assert!(matches!(result, Err(AppError::Timeout { .. })));
}
