

use super::*;
use crate::features::workspace_controller::{
    WorkspaceRestoreFailure, WorkspaceRestoreItemId, WorkspaceRestoreStatus,
};
use crate::panels::content::{
    ContentCloseFuture, ContentFactory, ContentInstance, ContentSavedState,
};
use gpui_kit::{AnyView, App, Context, Focusable as _, IntoElement, Render, Window, div};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
struct FailureSwitches {
    activation: AtomicBool,
    visibility: AtomicBool,
    focus: AtomicBool,
    creates: AtomicUsize,
}

struct RecoveryView {
    input: Entity<gpui_kit::component::input::InputState>,
}

impl Render for RecoveryView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::prelude::*;
        div().size_full().child(
            gpui_kit::component::input::Input::new(&self.input)
                .id("recovery-input")
                .w_full(),
        )
    }
}

struct RecoveryFactory(Arc<FailureSwitches>);

impl ContentFactory for RecoveryFactory {
    fn content_id(&self) -> &str {
        "fixture.recovery-content"
    }

    fn create(
        &self,
        _: &TabId,
        state: Option<&ContentSavedState>,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<Box<dyn ContentInstance>> {
        self.0.creates.fetch_add(1, Ordering::SeqCst);
        let text = match state {
            Some(state) => state.value["text"]
                .as_str()
                .ok_or_else(|| AppError::invalid("fixture state missing"))?,
            None => return Err(AppError::invalid("fixture state missing")),
        }
        .to_owned();
        Ok(Box::new(RecoveryContent {
            view: cx.new(|cx| RecoveryView {
                input: cx.new(|cx| {
                    gpui_kit::component::input::InputState::new(window, cx).default_value(text)
                }),
            }),
            switches: self.0.clone(),
        }))
    }
}

struct RecoveryContent {
    view: Entity<RecoveryView>,
    switches: Arc<FailureSwitches>,
}

impl ContentInstance for RecoveryContent {
    fn view(&self) -> AnyView {
        self.view.clone().into()
    }

    fn snapshot(&self, cx: &App) -> AppResult<ContentSavedState> {
        Ok(ContentSavedState {
            version: 1,
            value: serde_json::json!({"text": self.view.read(cx).input.read(cx).value().to_string()}),
        })
    }

    fn activate(&mut self, _: &mut Window, _: &mut App) -> AppResult<()> {
        if self.switches.activation.swap(false, Ordering::SeqCst) {
            return Err(AppError::infrastructure("fixture activation failed"));
        }
        Ok(())
    }

    fn visibility_changed(&mut self, visible: bool, _: bool, _: &mut App) -> AppResult<()> {
        if visible && self.switches.visibility.swap(false, Ordering::SeqCst) {
            return Err(AppError::infrastructure("fixture visibility failed"));
        }
        Ok(())
    }

    fn focus(&mut self, window: &mut Window, cx: &mut App) -> AppResult<()> {
        if self.switches.focus.swap(false, Ordering::SeqCst) {
            return Err(AppError::infrastructure("fixture focus failed"));
        }
        window.focus(&self.view.read(cx).input.read(cx).focus_handle(cx), cx);
        Ok(())
    }

    fn begin_close(&mut self, _: std::time::Instant, _: &mut App) -> AppResult<ContentCloseFuture> {
        Ok(Box::pin(async { Ok(()) }))
    }
}

fn exercise_failure(app: &mut TestAppContext, switches: Arc<FailureSwitches>) {
    let factory = Arc::new(RecoveryFactory(switches.clone()));
    let (runtime, root, _, visual) =
        fixture_with_configuration_and_services(app, Arc::new(EmptyConfiguration), |services| {
            services
        });
    root.update(visual, |root, _| {
        root.content_host.register(factory).unwrap()
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        window.activate_window();
        window.focus(&root.read(app).focus_handle.clone(), app);
    });
    visual.run_until_parked();
    let (tab_id, entity_id) = visual.update(|window, app| {
        window.draw(app).clear(app);
        root.update(app, |root, cx| {
            root.workspace_controller = Some(WorkspaceController::from_missing().unwrap());
            root.workspace_load_pending = false;
            let tab_id = root
                .open_content_tab(
                    &crate::panels::actions::OpenContentTab {
                        content_id: "fixture.recovery-content".into(),
                        title: "Recovery fixture".into(),
                        state_version: 1,
                        state: serde_json::json!({"text": "preserved-draft"}),
                    },
                    window,
                    cx,
                )
                .unwrap();
            let scope = tab_id.clone();
            assert_eq!(
                root.workspace_controller
                    .as_ref()
                    .unwrap()
                    .restore_status(&WorkspaceRestoreItemId::Tab(tab_id.clone())),
                Some(WorkspaceRestoreStatus::Failed(
                    WorkspaceRestoreFailure::ResourceFailure
                ))
            );
            assert!(root.content_failures.contains_key(&scope));
            (tab_id, root.content_host.view(&scope).unwrap().entity_id())
        })
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let input: gpui_kit::ElementId = "recovery-input".into();
        assert!(
            gpui_kit::base::test_support::snapshots(window)
                .iter()
                .all(|node| !node.visible() || !node.path().contains(&input)),
        );
    });
    click_root_button(visual, "retry-content");
    settle(&runtime, visual);
    root.read_with(visual, |root, app| {
        let scope = tab_id.clone();
        assert!(!root.content_failures.contains_key(&scope));
        assert_eq!(
            root.content_host.view(&scope).unwrap().entity_id(),
            entity_id
        );
        assert_eq!(
            root.content_host.snapshot(&scope, app).unwrap().value["text"],
            "preserved-draft"
        );
        assert_eq!(switches.creates.load(Ordering::SeqCst), 1);
    });
    click_root_button(visual, "recovery-input");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("edited-after-retry");
    visual.run_until_parked();
    root.read_with(visual, |root, app| {
        assert_eq!(
            root.content_host
                .snapshot(&tab_id, app)
                .unwrap()
                .value["text"],
            "edited-after-retry"
        );
    });
}

#[gpui_kit::test]
fn activation_failure_keeps_a_working_retry(app: &mut TestAppContext) {
    let switches = Arc::new(FailureSwitches::default());
    switches.activation.store(true, Ordering::SeqCst);
    exercise_failure(app, switches);
}

#[gpui_kit::test]
fn visibility_failure_keeps_a_working_retry(app: &mut TestAppContext) {
    let switches = Arc::new(FailureSwitches::default());
    switches.visibility.store(true, Ordering::SeqCst);
    exercise_failure(app, switches);
}

#[gpui_kit::test]
fn focus_failure_keeps_a_working_retry(app: &mut TestAppContext) {
    let switches = Arc::new(FailureSwitches::default());
    switches.focus.store(true, Ordering::SeqCst);
    exercise_failure(app, switches);
}

