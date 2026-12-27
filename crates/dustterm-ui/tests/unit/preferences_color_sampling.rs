
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use gpui_kit::{
    Entity, VisualTestContext,
    component::{Colorize as _, color_picker::ColorPickerState},
};
use dustterm_application::{
    AppError, AppResult,
    preferences::{
        TerminalKeywordHighlightStyle,
        color_sampler::{
            ColorSampleCancellation, ColorSampleOutcome, SampledColor, ScreenColorSampler,
        },
    },
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{PreferencesPanel, click, draw, fixture, pump_runtime};

#[derive(Clone)]
struct DeferredSampler {
    requests: Arc<Mutex<Vec<PendingSample>>>,
}

struct PendingSample {
    timeout: Duration,
    cancellation: CancellationToken,
    response: oneshot::Sender<AppResult<ColorSampleOutcome>>,
}

impl DeferredSampler {
    fn new() -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn take_request(&self) -> Option<PendingSample> {
        self.requests
            .lock()
            .expect("sampler request queue is not poisoned")
            .pop()
    }
}

#[async_trait]
impl ScreenColorSampler for DeferredSampler {
    async fn sample(
        &self,
        timeout: Duration,
        cancellation: CancellationToken,
    ) -> AppResult<ColorSampleOutcome> {
        let (response, result) = oneshot::channel();
        self.requests
            .lock()
            .expect("sampler request queue is not poisoned")
            .push(PendingSample {
                timeout,
                cancellation,
                response,
            });
        result
            .await
            .map_err(|_| AppError::invalid("Test text"))?
    }
}

impl PendingSample {
    fn resolve(self, result: AppResult<ColorSampleOutcome>) {
        let _ = self.response.send(result);
    }
}

fn prepare_sample(
    panel: &Entity<PreferencesPanel>,
    visual: &mut VisualTestContext,
    sampler: DeferredSampler,
) -> Entity<ColorPickerState> {
    visual.update(|_, cx| {
        panel.update(cx, |panel, _| {
            panel.attach_screen_color_sampler(Some(Arc::new(sampler)));
        });
    });
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    let picker = visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_keyword_rule_style(TerminalKeywordHighlightStyle::Custom, window, cx);
            let (target, picker) = panel
                .keyword_editor
                .colors
                .iter()
                .find(|field| field.target.id_part() == "light-foreground")
                .map(|field| (field.target, field.picker.clone()))
                .expect("light foreground picker exists");
            panel.update_keyword_editor_color(target, Some("#112233".to_owned()), window, cx);
            picker.update(cx, |state, cx| state.set_open(true, cx));
            picker
        })
    });
    draw(visual);
    picker
}

fn start_sample(
    panel: &Entity<PreferencesPanel>,
    picker: &Entity<ColorPickerState>,
    visual: &mut VisualTestContext,
) {
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.sample_keyword_screen_color(picker.clone(), window, cx)
        });
    });
    draw(visual);
}

fn wait_for_request(
    runtime: &tokio::runtime::Runtime,
    visual: &mut VisualTestContext,
    sampler: &DeferredSampler,
) -> PendingSample {
    for _ in 0..16 {
        pump_runtime(runtime, visual);
        if let Some(request) = sampler.take_request() {
            return request;
        }
    }
    panic!("screen color sampler did not receive the request");
}

fn draft_light_foreground(
    panel: &Entity<PreferencesPanel>,
    visual: &mut VisualTestContext,
) -> Option<String> {
    visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .and_then(|session| session.draft.custom_colors.as_ref())
            .and_then(|colors| colors.light.foreground.clone())
    })
}

fn displayed_color(
    picker: &Entity<ColorPickerState>,
    visual: &mut VisualTestContext,
) -> Option<gpui_kit::Hsla> {
    visual.update(|_, cx| picker.read(cx).displayed_color())
}

#[gpui_kit::test]
fn selected_sample_updates_current_keyword_color_draft(app: &mut gpui_kit::TestAppContext) {
    let (runtime, panel, _, visual) = fixture(app);
    let sampler = DeferredSampler::new();
    let picker = prepare_sample(&panel, visual, sampler.clone());
    start_sample(&panel, &picker, visual);
    let request = wait_for_request(&runtime, visual, &sampler);

    assert_eq!(request.timeout, Duration::from_secs(30));
    assert!(!request.cancellation.is_cancelled());
    assert!(!visual.update(|_, cx| picker.read(cx).is_open()));
    request.resolve(Ok(ColorSampleOutcome::Selected(SampledColor::new(
        0x12, 0xab, 0xef,
    ))));
    pump_runtime(&runtime, visual);

    assert_eq!(
        draft_light_foreground(&panel, visual).as_deref(),
        Some("#12ABEF")
    );
    assert_eq!(
        displayed_color(&picker, visual).unwrap().to_hex(),
        "#12ABEF"
    );
}

#[gpui_kit::test]
fn cancelled_sample_preserves_existing_color_without_error(app: &mut gpui_kit::TestAppContext) {
    let (runtime, panel, _, visual) = fixture(app);
    let sampler = DeferredSampler::new();
    let picker = prepare_sample(&panel, visual, sampler.clone());
    start_sample(&panel, &picker, visual);
    let request = wait_for_request(&runtime, visual, &sampler);
    request.resolve(Ok(ColorSampleOutcome::Cancelled(
        ColorSampleCancellation::Escape,
    )));
    pump_runtime(&runtime, visual);

    assert_eq!(
        draft_light_foreground(&panel, visual).as_deref(),
        Some("#112233")
    );
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.error.is_none()));
}

#[gpui_kit::test]
fn sample_error_preserves_existing_color_and_sets_editor_error(app: &mut gpui_kit::TestAppContext) {
    let (runtime, panel, _, visual) = fixture(app);
    let sampler = DeferredSampler::new();
    let picker = prepare_sample(&panel, visual, sampler.clone());
    start_sample(&panel, &picker, visual);
    let request = wait_for_request(&runtime, visual, &sampler);
    request.resolve(Err(AppError::unsupported("Test text 2")));
    pump_runtime(&runtime, visual);

    assert_eq!(
        draft_light_foreground(&panel, visual).as_deref(),
        Some("#112233")
    );
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.error.is_some()));
}

#[gpui_kit::test]
fn late_sample_after_rule_cancel_does_not_restore_or_change_draft(
    app: &mut gpui_kit::TestAppContext,
) {
    let (runtime, panel, _, visual) = fixture(app);
    let sampler = DeferredSampler::new();
    let picker = prepare_sample(&panel, visual, sampler.clone());
    start_sample(&panel, &picker, visual);
    let request = wait_for_request(&runtime, visual, &sampler);

    click(visual, "keyword-cancel");
    assert!(request.cancellation.is_cancelled());
    draw(visual);
    let color_after_cancel = displayed_color(&picker, visual);
    let draft_after_cancel = draft_light_foreground(&panel, visual);
    request.resolve(Ok(ColorSampleOutcome::Selected(SampledColor::new(
        0x44, 0x55, 0x66,
    ))));
    pump_runtime(&runtime, visual);

    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.session.is_none()));
    assert_eq!(draft_light_foreground(&panel, visual), draft_after_cancel);
    assert_eq!(displayed_color(&picker, visual), color_after_cancel);
}

#[gpui_kit::test]
fn late_sample_after_page_switch_does_not_change_picker(app: &mut gpui_kit::TestAppContext) {
    let (runtime, panel, _, visual) = fixture(app);
    let sampler = DeferredSampler::new();
    let picker = prepare_sample(&panel, visual, sampler.clone());
    let original_rule_id = visual.update(|_, cx| {
        let panel = panel.read(cx);
        let session = panel
            .keyword_editor
            .session
            .as_ref()
            .expect("new draft exists before sampling");
        assert!(session.is_new);
        session.draft.id.clone()
    });
    start_sample(&panel, &picker, visual);
    let request = wait_for_request(&runtime, visual, &sampler);

    click(visual, "preferences-nav-terminal");
    assert!(request.cancellation.is_cancelled());
    draw(visual);
    let color_after_page_switch = displayed_color(&picker, visual);
    let draft_after_page_switch = draft_light_foreground(&panel, visual);
    assert_eq!(draft_after_page_switch.as_deref(), Some("#112233"));
    request.resolve(Ok(ColorSampleOutcome::Selected(SampledColor::new(
        0x44, 0x55, 0x66,
    ))));
    pump_runtime(&runtime, visual);

    assert_eq!(displayed_color(&picker, visual), color_after_page_switch);
    assert_eq!(
        draft_light_foreground(&panel, visual),
        draft_after_page_switch
    );
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let session = panel
            .keyword_editor
            .session
            .as_ref()
            .expect("page navigation retains the rule draft");
        assert!(session.is_new);
        assert_eq!(session.draft.id, original_rule_id);
    });
    assert_eq!(
        draft_light_foreground(&panel, visual).as_deref(),
        Some("#112233")
    );

    click(visual, "preferences-nav-keywords");
    draw(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let session = panel
            .keyword_editor
            .session
            .as_ref()
            .expect("returning to keywords resumes the same draft");
        assert!(session.is_new);
        assert_eq!(session.draft.id, original_rule_id);
    });
    assert_eq!(
        draft_light_foreground(&panel, visual).as_deref(),
        Some("#112233")
    );
}

#[gpui_kit::test]
fn late_sample_after_rule_replacement_does_not_change_new_draft(
    app: &mut gpui_kit::TestAppContext,
) {
    let (runtime, panel, _, visual) = fixture(app);
    let sampler = DeferredSampler::new();
    let picker = prepare_sample(&panel, visual, sampler.clone());
    let old_rule_id = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .expect("first keyword rule draft exists")
            .draft
            .id
            .clone()
    });
    start_sample(&panel, &picker, visual);
    let request = wait_for_request(&runtime, visual, &sampler);

    click(visual, "keyword-cancel");
    click(visual, "keyword-new");
    assert!(request.cancellation.is_cancelled());
    let new_rule_id = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .expect("replacement keyword rule draft exists")
            .draft
            .id
            .clone()
    });
    assert_ne!(new_rule_id, old_rule_id);
    draw(visual);
    let color_after_replacement = displayed_color(&picker, visual);
    let draft_after_replacement = draft_light_foreground(&panel, visual);
    request.resolve(Ok(ColorSampleOutcome::Selected(SampledColor::new(
        0x44, 0x55, 0x66,
    ))));
    pump_runtime(&runtime, visual);

    assert_eq!(
        draft_light_foreground(&panel, visual),
        draft_after_replacement
    );
    assert_eq!(displayed_color(&picker, visual), color_after_replacement);
}
