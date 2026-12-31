
use super::*;
use crate::features::preferences::panel::terminal::KeywordPresetNotice;
use gpui_kit::{
    Context, Focusable as _, IntoElement, Render, Window, base::ElementExt as _, div, prelude::*,
};
use dustterm_application::preferences::{
    InterfaceDensity, KeywordHighlightPresetGroupId, TerminalKeywordHighlightRule,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{cell::Cell, rc::Rc};

trait KeywordPresetNoticeMessage {
    fn message(&self) -> &str;
}

impl KeywordPresetNoticeMessage for KeywordPresetNotice {
    fn message(&self) -> &str {
        match self {
            Self::Info(message)
            | Self::Success(message)
            | Self::Warning(message)
            | Self::Error(message) => message,
        }
    }
}

#[derive(Clone)]
struct FailOnceSettingsRepository {
    backing: MemorySettingsRepository,
    fail_next: Arc<AtomicBool>,
}

#[async_trait]
impl SettingsRepository for FailOnceSettingsRepository {
    async fn load_settings(&self) -> AppResult<VersionedSettings> {
        self.backing.load_settings().await
    }

    async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(AppError::infrastructure("Test text"));
        }
        self.backing.save_settings(settings, revision).await
    }
}

#[async_trait]
impl ConfigurationRepository for FailOnceSettingsRepository {
    fn recovery_state(&self) -> ConfigurationRecoveryState {
        self.backing.recovery_state()
    }

    async fn read(&self, path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        self.backing.read(path).await
    }

    async fn write(
        &self,
        path: ConfigDocumentPath,
        source: String,
        revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        self.backing.write(path, source, revision).await
    }
}

fn fixture_with_save_failure(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Entity<PreferencesPanel>,
    MemorySettingsRepository,
    Arc<AtomicBool>,
    &mut VisualTestContext,
) {
    app.update(crate::init);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let repository = MemorySettingsRepository::new();
    let fail_next = Arc::new(AtomicBool::new(false));
    let preferences = PreferencesService::new(Arc::new(FailOnceSettingsRepository {
        backing: repository.clone(),
        fail_next: fail_next.clone(),
    }));
    let profiles = ProfileService::new(Arc::new(repository.clone()), Arc::new(TestDefaultShell));
    let services = PreferencesPanelServices {
        preferences,
        profiles,
        vault_keys: None,
        configuration_changes: None,
        configuration_directory: None,
        executor,
    };
    let mounted = std::rc::Rc::new(std::cell::RefCell::new(None));
    let mounted_panel = mounted.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let panel = cx.new(|cx| PreferencesPanel::new(services, window, cx));
        *mounted_panel.borrow_mut() = Some(panel.clone());
        gpui_kit::base::Root::new(panel, window, cx)
    });
    let panel = mounted.borrow_mut().take().unwrap();
    pump_runtime(&runtime, visual);
    (runtime, panel, repository, fail_next, visual)
}

fn saved_keyword_id(rules: &[TerminalKeywordHighlightRule], pattern: &str) -> String {
    rules
        .iter()
        .find(|rule| rule.pattern == pattern)
        .unwrap_or_else(|| panic!("saved keyword rule {pattern:?} is missing"))
        .id
        .clone()
}

fn assert_keyword_session(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    rule_id: &str,
    pattern: &str,
) {
    let (actual_id, actual_pattern) = visual.update(|_, cx| {
        let session = panel.read(cx).keyword_editor.session.as_ref().unwrap();
        (session.draft.id.clone(), session.draft.pattern.clone())
    });
    assert_eq!(
        actual_id, rule_id,
        "keyword selection did not reach its target"
    );
    assert_eq!(
        actual_pattern, pattern,
        "unexpected draft for keyword {rule_id}"
    );
}

fn select_saved_keyword(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    rule_id: &str,
    pattern: &str,
    delta_y: f32,
) {
    let selector = format!("keyword-rule-{rule_id}");
    scroll_until_visible(visual, &selector, "keyword-rule-list-viewport", delta_y);
    click(visual, &selector);
    assert_keyword_session(visual, panel, rule_id, pattern);
}

#[gpui_kit::test]
fn keyword_rule_switch_preserves_drafts_by_identity(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "first-rule", "first-note", None);
    create_keyword_rule(
        &runtime,
        visual,
        "second-rule",
        "second-note",
        Some("keyword-save"),
    );
    let saved = repository.snapshot().0.terminal.keyword_highlights.rules;
    let first = saved_keyword_id(&saved, "first-rule");
    let second = saved_keyword_id(&saved, "second-rule");

    select_saved_keyword(visual, &panel, &first, "first-rule", 8.);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "first-draft",
    );
    assert_keyword_session(visual, &panel, &first, "first-draft");
    select_saved_keyword(visual, &panel, &second, "second-rule", -8.);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "second-draft",
    );
    assert_keyword_session(visual, &panel, &second, "second-draft");
    select_saved_keyword(visual, &panel, &first, "first-draft", 8.);
    assert_eq!(
        repository.snapshot().0.terminal.keyword_highlights.rules,
        saved
    );
    select_saved_keyword(visual, &panel, &second, "second-draft", -8.);
}

#[gpui_kit::test]
fn keyword_new_rule_draft_resumes_after_switch(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "existing-rule", "", None);
    let existing_id = repository.snapshot().0.terminal.keyword_highlights.rules[0]
        .id
        .clone();
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "new-rule-draft",
    );
    let draft_id = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .id
            .clone()
    });
    click(visual, &format!("keyword-rule-{existing_id}"));
    click(visual, "keyword-new");
    let (current_id, current_pattern) = visual.update(|_, cx| {
        let session = panel.read(cx).keyword_editor.session.as_ref().unwrap();
        (session.draft.id.clone(), session.draft.pattern.clone())
    });
    assert_eq!(current_id, draft_id);
    assert_eq!(current_pattern, "new-rule-draft");
}

#[gpui_kit::test]
fn keyword_save_receipt_does_not_replace_switched_session(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "pending-first", "", None);
    create_keyword_rule(&runtime, visual, "pending-second", "", Some("keyword-save"));
    let rules = repository.snapshot().0.terminal.keyword_highlights.rules;
    let first = saved_keyword_id(&rules, "pending-first");
    let second = saved_keyword_id(&rules, "pending-second");
    select_saved_keyword(visual, &panel, &first, "pending-first", 8.);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "saved-first",
    );
    assert_keyword_session(visual, &panel, &first, "saved-first");
    click(visual, "keyword-save");
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.save_pending.is_some()));
    select_saved_keyword(visual, &panel, &second, "pending-second", -8.);
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.save_pending.is_some()));
    pump_runtime(&runtime, visual);

    assert_keyword_session(visual, &panel, &second, "pending-second");
    assert_eq!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .iter()
            .find(|rule| rule.id == first)
            .unwrap()
            .pattern,
        "saved-first"
    );
    select_saved_keyword(visual, &panel, &first, "saved-first", 8.);
}

#[gpui_kit::test]
fn keyword_external_change_keeps_draft_without_overwrite(app: &mut TestAppContext) {
    let (runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "external-rule", "", None);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "local-draft",
    );
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| {
                    settings.terminal.keyword_highlights.rules[0].note =
                        "external-update".to_owned()
                },
                cx,
            );
        })
    });
    click(visual, "keyword-save");
    let (draft, error, pending) = visual.update(|_, cx| {
        let editor = &panel.read(cx).keyword_editor;
        (
            editor.session.as_ref().unwrap().draft.pattern.clone(),
            editor.error.clone(),
            editor.save_pending.is_some(),
        )
    });
    assert_eq!(draft, "local-draft");
    assert!(error.is_some());
    assert!(!pending);
}

#[gpui_kit::test]
fn keyword_failed_new_rule_save_can_retry_without_duplicate(app: &mut TestAppContext) {
    let (runtime, panel, repository, fail_next, visual) = fixture_with_save_failure(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "first-attempt",
    );
    let draft_id = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .id
            .clone()
    });
    fail_next.store(true, Ordering::SeqCst);
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.error.is_some()));
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "retried-rule",
    );
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);
    let saved = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, draft_id);
    assert_eq!(saved[0].pattern, "retried-rule");
}

#[gpui_kit::test]
fn keyword_failed_new_rule_cancel_does_not_persist(app: &mut TestAppContext) {
    let (runtime, panel, repository, fail_next, visual) = fixture_with_save_failure(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "cancel-after-failure",
    );
    fail_next.store(true, Ordering::SeqCst);
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);
    click(visual, "keyword-cancel");
    pump_runtime(&runtime, visual);
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .unwrap()
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    }));
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );
}

#[gpui_kit::test]
fn keyword_conflict_does_not_resubmit_before_explicit_retry(app: &mut TestAppContext) {
    use dustterm_application::preferences::ThemeMode;

    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "conflicted-rule",
    );

    let mut external = repository.snapshot().0;
    external.theme_mode = if external.theme_mode == ThemeMode::Dark {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    runtime
        .block_on(repository.save_settings(external.clone(), None))
        .unwrap();
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);

    let (stored, saves) = repository.snapshot();
    assert_eq!(saves, 1, "a rejected keyword must not be replayed");
    assert_eq!(stored.theme_mode, external.theme_mode);
    assert!(stored.terminal.keyword_highlights.rules.is_empty());
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let session = panel.keyword_editor.session.as_ref().unwrap();
        assert!(session.is_new);
        assert_eq!(session.draft.pattern, "conflicted-rule");
        assert!(panel.keyword_editor.error.is_some());
        assert!(
            panel
                .settings_snapshot()
                .unwrap()
                .terminal
                .keyword_highlights
                .rules
                .is_empty()
        );
    });

    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);
    let (stored, saves) = repository.snapshot();
    assert_eq!(saves, 2);
    assert_eq!(stored.theme_mode, external.theme_mode);
    assert_eq!(stored.terminal.keyword_highlights.rules.len(), 1);
    assert_eq!(
        stored.terminal.keyword_highlights.rules[0].pattern,
        "conflicted-rule"
    );
}

#[gpui_kit::test]
fn keyword_parked_new_rule_remains_accessible_at_limit(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    let rules = (0..64)
        .map(|index| TerminalKeywordHighlightRule::new(format!("limit-{index:02}"), ""))
        .collect::<Vec<_>>();
    let selected = format!("keyword-rule-{}", rules[0].id);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| settings.terminal.keyword_highlights.rules = rules,
                cx,
            );
        })
    });
    pump_runtime(&runtime, visual);
    click(visual, &selected);
    click(visual, "keyword-delete");
    visual.update(|_, cx| {
        panel.update(cx, |panel, _| {
            panel
                .keyword_editor
                .undo_receipt
                .as_mut()
                .expect("delete must offer an undo receipt")
                .expires_at = std::time::Instant::now() + std::time::Duration::from_secs(300);
        });
    });
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "unsaved-at-limit",
    );
    click(visual, "keyword-undo-delete");
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.has_parked_new()));
    click(visual, "keyword-new");
    visual.update(|_, cx| {
        let session = panel.read(cx).keyword_editor.session.as_ref().unwrap();
        assert!(session.is_new);
        assert_eq!(session.draft.pattern, "unsaved-at-limit");
    });
    click(visual, "keyword-save");
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.error.is_some()));
    click(visual, "keyword-cancel");
    pump_runtime(&runtime, visual);
    assert_eq!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .len(),
        64
    );
    assert!(!visual.update(|_, cx| panel.read(cx).keyword_editor.has_parked_new()));
}

#[gpui_kit::test]
fn keyword_drafts_survive_settings_section_navigation(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "saved-rule", "", None);
    let saved_id = repository.snapshot().0.terminal.keyword_highlights.rules[0]
        .id
        .clone();
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "edited-existing",
    );
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "edited-new",
    );
    click(visual, "preferences-nav-terminal");
    click(visual, "preferences-nav-keywords");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "edited-new"
    );
    click(visual, &format!("keyword-rule-{saved_id}"));
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "edited-existing"
    );
    click(visual, "keyword-new");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "edited-new"
    );
    assert_eq!(
        repository.snapshot().0.terminal.keyword_highlights.rules[0].pattern,
        "saved-rule"
    );
}

#[gpui_kit::test]
fn keyword_close_confirmation_preserves_or_discards_draft(app: &mut TestAppContext) {
    let (_runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "close-draft",
    );
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    draw(visual);
    assert_rendered(visual, "preferences-close-cancel");
    click(visual, "preferences-close-cancel");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "close-draft"
    );
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    draw(visual);
    click(visual, "preferences-close-discard");
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.session.is_none()));
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );
}

fn deliver_confirmation_frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(
            window.simulate_next_frame(cx) > 0,
            "opening the confirmation must schedule a frame callback"
        );
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
}

fn assert_leave_confirmation_tab_cycle(
    visual: &mut VisualTestContext,
    keep: &gpui_kit::FocusHandle,
    discard: &gpui_kit::FocusHandle,
) {
    assert!(visual.update(|window, _| keep.is_focused(window)));
    for (key, expected) in [
        ("tab", discard),
        ("tab", keep),
        ("shift-tab", discard),
        ("shift-tab", keep),
    ] {
        visual.simulate_keystrokes(key);
        draw(visual);
        assert!(
            visual.update(|window, _| expected.is_focused(window)),
            "{key}"
        );
    }
}

#[gpui_kit::test]
fn keyword_close_confirmation_traps_focus_and_escape_restores_input(app: &mut TestAppContext) {
    let (_runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "close-focus-draft",
    );
    let previous = visual.update(|window, cx| window.focused(cx)).unwrap();
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    deliver_confirmation_frame(visual);
    let (keep, discard) = visual.update(|_, cx| {
        let focus = &panel.read(cx).close_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    assert_leave_confirmation_tab_cycle(visual, &keep, &discard);
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).close_confirmation));
    assert_eq!(
        visual.update(|window, cx| window.focused(cx)),
        Some(previous)
    );
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "close-focus-draft"
    );
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );
}

#[gpui_kit::test]
fn keyword_quit_confirmation_traps_focus_and_escape_restores_input(app: &mut TestAppContext) {
    let (_runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "quit-focus-draft",
    );
    let previous = visual.update(|window, cx| window.focused(cx)).unwrap();
    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    deliver_confirmation_frame(visual);
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    assert!(!visual.update(|_, cx| panel.read(cx).close_confirmation));
    let (keep, discard) = visual.update(|_, cx| {
        let focus = &panel.read(cx).quit_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    assert_leave_confirmation_tab_cycle(visual, &keep, &discard);
    visual.simulate_keystrokes("tab");
    draw(visual);
    assert!(visual.update(|window, _| discard.is_focused(window)));
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.focus_initial_control(window, cx));
    });
    assert!(visual.update(|window, _| discard.is_focused(window)));
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.focus_navigation_search(window, cx));
    });
    assert!(visual.update(|window, _| discard.is_focused(window)));
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).quit_confirmation));
    assert_eq!(
        visual.update(|window, cx| window.focused(cx)),
        Some(previous)
    );
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "quit-focus-draft"
    );
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );
}

#[gpui_kit::test]
fn keyword_dense_list_keeps_close_and_quit_confirmation_focus(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    let rules = (0..64)
        .map(|index| TerminalKeywordHighlightRule::new(format!("focus-{index:02}"), ""))
        .collect::<Vec<_>>();
    let first = format!("keyword-rule-{}", rules[0].id);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| settings.terminal.keyword_highlights.rules = rules,
                cx,
            );
        });
    });
    pump_runtime(&runtime, visual);
    click(visual, &first);
    replace_keyword_field(
        visual,
        "keyword-note-field",
        "keyword-rule-editor-viewport",
        8.,
        "dense-focus-draft",
    );
    let observed_targets = visual.update(|window, _| {
        gpui_kit::base::test_support::snapshots(window)
            .iter()
            .filter(|element| matches!(element.try_focused(), Ok(Some(_))))
            .count()
    });
    assert!(
        observed_targets > 100,
        "dense focus fixture has only {observed_targets} targets"
    );

    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    draw(visual);
    deliver_confirmation_frame(visual);
    let (keep, discard) = visual.update(|_, cx| {
        let focus = &panel.read(cx).close_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    for _ in 0..3 {
        assert_leave_confirmation_tab_cycle(visual, &keep, &discard);
    }
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).close_confirmation));

    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    deliver_confirmation_frame(visual);
    let (keep, discard) = visual.update(|_, cx| {
        let focus = &panel.read(cx).quit_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    for _ in 0..3 {
        assert_leave_confirmation_tab_cycle(visual, &keep, &discard);
    }
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).quit_confirmation));
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .note
            .clone()),
        "dense-focus-draft"
    );
    let saved = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(saved.len(), 64);
    assert_eq!(saved[0].note, "");
}

struct NarrowKeywordFixtureView {
    panel: Entity<PreferencesPanel>,
    painted_line_height: Rc<Cell<Pixels>>,
}

impl Render for NarrowKeywordFixtureView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let painted_line_height = self.painted_line_height.clone();
        div()
            .size_full()
            .text_size(px(14.))
            .on_prepaint(move |_, window, _| {
                painted_line_height.set(window.line_height());
            })
            .child(self.panel.clone())
    }
}

fn narrow_keyword_fixture(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Entity<PreferencesPanel>,
    MemorySettingsRepository,
    Rc<Cell<Pixels>>,
    &mut VisualTestContext,
) {
    app.update(crate::init);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let repository = MemorySettingsRepository::new();
    let services = PreferencesPanelServices {
        preferences: PreferencesService::new(Arc::new(repository.clone())),
        profiles: ProfileService::new(Arc::new(repository.clone()), Arc::new(TestDefaultShell)),
        vault_keys: None,
        configuration_changes: None,
        configuration_directory: None,
        executor,
    };
    let mounted = Rc::new(std::cell::RefCell::new(None));
    let mounted_panel = mounted.clone();
    let painted_line_height = Rc::new(Cell::new(px(0.)));
    let view_line_height = painted_line_height.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let panel = cx.new(|cx| PreferencesPanel::new(services, window, cx));
        *mounted_panel.borrow_mut() = Some(panel.clone());
        let view = cx.new(|_| NarrowKeywordFixtureView {
            panel,
            painted_line_height: view_line_height,
        });
        gpui_kit::base::Root::new(view, window, cx)
    });
    let panel = mounted.borrow_mut().take().unwrap();
    pump_runtime(&runtime, visual);
    (runtime, panel, repository, painted_line_height, visual)
}

#[gpui_kit::test]
fn keyword_narrow_window_keeps_scroll_regions_operable(app: &mut TestAppContext) {
    let (runtime, panel, repository, painted_line_height, visual) = narrow_keyword_fixture(app);
    visual.simulate_resize(size(px(768.), px(552.)));
    draw(visual);
    for density in [InterfaceDensity::Spacious, InterfaceDensity::Compact] {
        visual.update(|_, cx| {
            panel.update(cx, |panel, cx| {
                panel.edit_settings(|settings| settings.interface_density = density, cx);
            });
        });
        pump_runtime(&runtime, visual);
    }
    assert_eq!(
        repository.snapshot().0.interface_density,
        InterfaceDensity::Compact
    );
    assert!(painted_line_height.get() > px(0.));
    assert_ne!(
        painted_line_height.get(),
        visual.update(|window, _| window.line_height()),
        "fixture must distinguish inherited paint and default event line heights"
    );
    click(visual, "preferences-nav-keywords");
    let rules = (0..63)
        .map(|index| TerminalKeywordHighlightRule::new(format!("narrow-{index:02}"), "fixture"))
        .collect::<Vec<_>>();
    let first_selector = format!("keyword-rule-{}", rules[0].id);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| settings.terminal.keyword_highlights.rules = rules,
                cx,
            );
        });
    });
    pump_runtime(&runtime, visual);
    click(visual, "keyword-new");
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    draw(visual);

    let (list, editor, content) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.keyword_editor.list_scroll.bounds(),
            panel.keyword_editor.editor_scroll.bounds(),
            panel.content_scroll.bounds(),
        )
    });
    let rule = target_geometry(visual, &first_selector).0;
    let pattern = target_geometry(visual, "keyword-pattern-field").0;
    let note = target_geometry(visual, "keyword-note-field").0;
    assert!(
        list.size.height >= px(64.) && list.size.height >= rule.size.height,
        "keyword list cannot show a full rule: list={list:?}, rule={rule:?}, content={content:?}"
    );
    assert!(
        editor.size.height >= pattern.size.height && editor.size.height >= note.size.height,
        "keyword editor cannot show a full field: editor={editor:?}, pattern={pattern:?}, note={note:?}, content={content:?}"
    );

    reveal_narrow_keyword_outer(visual, &panel, "keyword-rule-editor-viewport");
    for (selector, value) in [
        ("keyword-pattern-field", "narrow-new-rule"),
        ("keyword-note-field", "narrow note"),
    ] {
        reveal_narrow_keyword_editor_field(visual, &panel, selector);
        click(visual, selector);
        visual.simulate_keystrokes("secondary-a backspace");
        visual.simulate_input(value);
        draw(visual);
    }
    let new_id = visual.update(|_, cx| {
        let session = panel.read(cx).keyword_editor.session.as_ref().unwrap();
        assert_eq!(session.draft.pattern, "narrow-new-rule");
        assert_eq!(session.draft.note, "narrow note");
        session.draft.id.clone()
    });
    reveal_narrow_keyword_outer(visual, &panel, "keyword-rule-editor-footer");
    let save = target_geometry(visual, "keyword-save");
    let content = visual.update(|_, cx| panel.read(cx).content_scroll.bounds());
    assert!(save.1 && keyword_bounds_inside(save.0, content));
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);
    let saved = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(saved.len(), 64);
    assert!(saved.iter().any(|rule| {
        rule.id == new_id && rule.pattern == "narrow-new-rule" && rule.note == "narrow note"
    }));

    reveal_narrow_keyword_outer(visual, &panel, "keyword-rule-list-viewport");
    let before = visual.update(|_, cx| panel.read(cx).content_scroll.offset());
    let list = visual.update(|_, cx| panel.read(cx).keyword_editor.list_scroll.bounds());
    visual.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5_000.))),
        ..Default::default()
    });
    draw(visual);
    let after = visual.update(|_, cx| panel.read(cx).content_scroll.offset());
    assert_eq!(
        before, after,
        "list scrolling moved the outer settings page"
    );
    let last_selector = format!("keyword-rule-{new_id}");
    let last = target_geometry(visual, &last_selector);
    let (content, list) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.content_scroll.bounds(),
            panel.keyword_editor.list_scroll.bounds(),
        )
    });
    assert!(
        last.1 && keyword_bounds_inside(last.0, content.intersect(&list)),
        "saved final rule is clipped: rule={:?}, list={list:?}, content={content:?}",
        last.0
    );
    click(visual, &last_selector);
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .map(|session| session.draft.id.clone())),
        Some(new_id)
    );

    // The page may already be at its end, so leave some place below.
    visual.update(|_, cx| {
        let scroll = &panel.read(cx).content_scroll;
        let offset = scroll.offset();
        scroll.set_offset(point(offset.x, (offset.y + px(40.)).min(px(0.))));
    });
    draw(visual);
    let (outer_before, list_before, outer_max, list) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.content_scroll.offset(),
            panel.keyword_editor.list_scroll.offset(),
            panel.content_scroll.max_offset(),
            panel.keyword_editor.list_scroll.bounds(),
        )
    });
    assert!(
        outer_before.y + outer_max.y > px(12.),
        "outer page needs remaining scroll space to test list edge propagation"
    );
    visual.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-12.))),
        ..Default::default()
    });
    draw(visual);
    let (outer_after, list_after) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.content_scroll.offset(),
            panel.keyword_editor.list_scroll.offset(),
        )
    });
    assert_eq!(list_before, list_after, "list is already at the lower edge");
    assert!(
        outer_after.y < outer_before.y,
        "scrolling beyond the list edge must continue the outer page"
    );

    let (outer_before, list_before, position) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        let content = panel.content_scroll.bounds();
        let list = panel.keyword_editor.list_scroll.bounds();
        assert!(!content.intersect(&list).is_empty());
        (
            panel.content_scroll.offset(),
            panel.keyword_editor.list_scroll.offset(),
            content.intersect(&list).center(),
        )
    });
    visual.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., -3.)),
        ..Default::default()
    });
    draw(visual);
    let (outer_after, list_after) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.content_scroll.offset(),
            panel.keyword_editor.list_scroll.offset(),
        )
    });
    assert_eq!(list_before, list_after, "line scroll is at the list bottom");
    assert!(
        outer_after.y < outer_before.y,
        "line scrolling at the lower edge must continue the outer page"
    );

    let (outer_before, position) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        let clip = panel
            .content_scroll
            .bounds()
            .intersect(&panel.keyword_editor.list_scroll.bounds());
        assert!(!clip.is_empty());
        (panel.content_scroll.offset(), clip.center())
    });
    visual.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., 1_000.)),
        ..Default::default()
    });
    draw(visual);
    let (outer_after, list_after) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.content_scroll.offset(),
            panel.keyword_editor.list_scroll.offset(),
        )
    });
    assert_eq!(outer_before, outer_after, "line scrolling moved both areas");
    assert_eq!(list_after.y, px(0.), "line scrolling must reach list top");

    let (outer_before, position) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        let clip = panel
            .content_scroll
            .bounds()
            .intersect(&panel.keyword_editor.list_scroll.bounds());
        assert!(!clip.is_empty());
        (panel.content_scroll.offset(), clip.center())
    });
    visual.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., 1.)),
        ..Default::default()
    });
    draw(visual);
    let (outer_after, list_after) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.content_scroll.offset(),
            panel.keyword_editor.list_scroll.offset(),
        )
    });
    assert_eq!(list_after.y, px(0.), "line scroll is at the list top");
    assert!(
        outer_after.y > outer_before.y,
        "line scrolling at the upper edge must continue the outer page"
    );
}

fn reveal_narrow_keyword_outer(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    selector: &str,
) {
    for _ in 0..24 {
        draw(visual);
        let (target, content) = visual.update(|window, cx| {
            (
                window.debug_selector_bounds(selector).unwrap(),
                panel.read(cx).content_scroll.bounds(),
            )
        });
        if keyword_bounds_inside(target, content) {
            return;
        }
        let delta = if target.top() < content.top() {
            (content.top() - target.top()).as_f32() + 4.
        } else {
            -((target.bottom() - content.bottom()).as_f32() + 4.)
        };
        visual.simulate_event(ScrollEvent {
            position: point(content.left() + px(2.), content.center().y),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
    }
    panic!("{selector} could not be brought into the narrow settings body");
}

fn reveal_narrow_keyword_editor_field(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    selector: &str,
) {
    for _ in 0..32 {
        let target = target_geometry(visual, selector);
        let (content, editor, outer_before) = visual.update(|_, cx| {
            let panel = panel.read(cx);
            (
                panel.content_scroll.bounds(),
                panel.keyword_editor.editor_scroll.bounds(),
                panel.content_scroll.offset(),
            )
        });
        let clip = content.intersect(&editor);
        if target.1 && keyword_bounds_inside(target.0, clip) {
            return;
        }
        assert!(
            clip.size.height >= target.0.size.height,
            "{selector} cannot fit: target={:?}, editor={editor:?}, content={content:?}",
            target.0
        );
        let delta = if target.0.top() < clip.top() {
            (clip.top() - target.0.top()).as_f32() + 4.
        } else {
            -((target.0.bottom() - clip.bottom()).as_f32() + 4.)
        };
        visual.simulate_event(ScrollEvent {
            position: clip.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        draw(visual);
        let outer_after = visual.update(|_, cx| panel.read(cx).content_scroll.offset());
        assert_eq!(
            outer_before, outer_after,
            "editor scrolling moved the outer settings page while revealing {selector}"
        );
    }
    panic!("{selector} could not be fully revealed in the narrow editor");
}

fn keyword_bounds_inside(bounds: Bounds<Pixels>, clip: Bounds<Pixels>) -> bool {
    !bounds.is_empty()
        && bounds.left() >= clip.left()
        && bounds.right() <= clip.right()
        && bounds.top() >= clip.top()
        && bounds.bottom() <= clip.bottom()
}

fn assert_pending_frame_preserves_confirmation(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    quit: bool,
) {
    visual.update(|window, app| {
        let keep = if quit {
            panel.read(app).quit_confirmation_focus.keep_editing.clone()
        } else {
            panel
                .read(app)
                .close_confirmation_focus
                .keep_editing
                .clone()
        };
        panel.update(app, |panel, cx| {
            if quit {
                assert!(!panel.request_quit(cx));
                assert!(panel.quit_confirmation);
            } else {
                panel.request_close(cx);
                assert!(panel.close_confirmation);
            }
            panel.focus_initial_control(window, cx);
        });
        assert!(keep.is_focused(window));
        assert!(window.simulate_next_frame(app) > 0);
        assert!(
            keep.is_focused(window),
            "a previous frame callback moved focus outside the confirmation"
        );
    });
}

#[gpui_kit::test]
fn keyword_close_confirmation_blocks_deferred_navigation_focus(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "navigation-focus-draft",
    );

    click(visual, "preferences-nav-appearance");
    let content = visual.update(|_, cx| panel.read(cx).settings_content_focus.clone());
    visual.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
        assert!(content.is_focused(window));
    });

    click(visual, "preferences-nav-appearance");
    assert_pending_frame_preserves_confirmation(visual, &panel, false);
}

#[gpui_kit::test]
fn keyword_quit_confirmation_blocks_deferred_shortcut_focus(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "shortcut-focus-draft",
    );
    click(visual, "preferences-nav-shortcuts");
    let content = visual.update(|_, cx| panel.read(cx).settings_content_focus.clone());
    visual.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
        assert!(content.is_focused(window));
    });

    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "windows"
    };
    let record = format!("shortcut-record-settings.open-{platform}");
    scroll_until_visible(visual, &record, "settings-shortcut-header", -8.);
    click(visual, &record);
    assert!(visual.update(|_, cx| panel.read(cx).shortcut_capture.is_some()));
    visual.simulate_keystrokes("escape");
    assert!(visual.update(|_, cx| panel.read(cx).shortcut_capture.is_none()));
    visual.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
        assert!(content.is_focused(window));
    });

    click(visual, &record);
    assert!(visual.update(|_, cx| panel.read(cx).shortcut_capture.is_some()));
    visual.simulate_keystrokes("escape");
    assert!(visual.update(|_, cx| panel.read(cx).shortcut_capture.is_none()));
    assert_pending_frame_preserves_confirmation(visual, &panel, true);
}

#[gpui_kit::test]
fn keyword_submitted_save_survives_close_without_discard_prompt(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "pending-save",
    );
    click(visual, "keyword-save");
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.save_pending.is_some()));
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).close_confirmation));
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.session.is_some()));
    pump_runtime(&runtime, visual);
    assert_eq!(
        repository.snapshot().0.terminal.keyword_highlights.rules[0].pattern,
        "pending-save"
    );
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.save_pending.is_none()));
}

#[gpui_kit::test]
fn keyword_close_discards_other_drafts_but_retains_pending_failure(app: &mut TestAppContext) {
    let (runtime, panel, repository, fail_next, visual) = fixture_with_save_failure(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "first", "", None);
    create_keyword_rule(&runtime, visual, "second", "", Some("keyword-save"));
    let rules = repository.snapshot().0.terminal.keyword_highlights.rules;
    let first = saved_keyword_id(&rules, "first");
    let second = saved_keyword_id(&rules, "second");
    select_saved_keyword(visual, &panel, &first, "first", 8.);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "discard-me",
    );
    assert_keyword_session(visual, &panel, &first, "discard-me");
    select_saved_keyword(visual, &panel, &second, "second", -8.);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "retain-on-failure",
    );
    assert_keyword_session(visual, &panel, &second, "retain-on-failure");
    fail_next.store(true, Ordering::SeqCst);
    click(visual, "keyword-save");
    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.save_pending.is_some()));
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    draw(visual);
    assert!(
        visual.update(|_, cx| panel.read(cx).close_confirmation),
        "the other unsaved keyword draft must require confirmation"
    );
    click(visual, "preferences-close-discard");
    pump_runtime(&runtime, visual);

    assert!(visual.update(|_, cx| panel.read(cx).keyword_editor.error.is_some()));
    assert_eq!(
        repository.snapshot().0.terminal.keyword_highlights.rules,
        rules
    );
    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.begin_modal_session(window, cx));
    });
    assert!(visual.update(|_, cx| panel.read(cx).quit_confirmation));
    assert_keyword_session(visual, &panel, &second, "retain-on-failure");
    draw(visual);
    click(visual, "preferences-quit-cancel");
    click(visual, "preferences-nav-keywords");
    select_saved_keyword(visual, &panel, &first, "first", 8.);
    select_saved_keyword(visual, &panel, &second, "retain-on-failure", -8.);
}

#[gpui_kit::test]
fn keyword_parked_draft_requires_quit_confirmation(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "first", "", None);
    create_keyword_rule(&runtime, visual, "second", "", Some("keyword-save"));
    let rules = repository.snapshot().0.terminal.keyword_highlights.rules;
    let first = format!("keyword-rule-{}", rules[0].id);
    let second = format!("keyword-rule-{}", rules[1].id);
    scroll_until_visible(visual, &first, "keyword-rule-list-viewport", 8.);
    click(visual, &first);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "parked-edit",
    );
    scroll_until_visible(visual, &second, "keyword-rule-list-viewport", -8.);
    click(visual, &second);
    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    draw(visual);
    click(visual, "preferences-quit-cancel");
    scroll_until_visible(visual, &first, "keyword-rule-list-viewport", 8.);
    click(visual, &first);
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()),
        "parked-edit"
    );
    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    draw(visual);
    click(visual, "preferences-quit-confirm");
    assert_eq!(
        repository.snapshot().0.terminal.keyword_highlights.rules,
        rules
    );
}

#[gpui_kit::test]
fn keyword_delete_undo_restores_edited_draft(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "deleted-rule", "", None);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "unsaved-draft",
    );
    click(visual, "keyword-delete");
    click(visual, "keyword-undo-delete");
    let current = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .unwrap()
            .draft
            .pattern
            .clone()
    });
    assert_eq!(current, "unsaved-draft");
    pump_runtime(&runtime, visual);
    assert_eq!(
        repository.snapshot().0.terminal.keyword_highlights.rules[0].pattern,
        "deleted-rule"
    );
}

#[gpui_kit::test]
fn keyword_rule_summary_fits_button_across_themes_and_list_sizes(app: &mut TestAppContext) {
    use dustterm_application::preferences::ThemeMode;

    let (runtime, panel, _repository, _line_height, visual) = narrow_keyword_fixture(app);
    click(visual, "preferences-nav-keywords");
    for window_size in [size(px(1360.), px(850.)), size(px(768.), px(552.))] {
        visual.simulate_resize(window_size);
        for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
            for count in [1, 64] {
                let rules = (0..count)
                    .map(|index| {
                        TerminalKeywordHighlightRule::new(
                            format!("Rule-{index:02}-{}", "long-pattern-".repeat(8)),
                            "Test text 2".repeat(8),
                        )
                    })
                    .collect::<Vec<_>>();
                let first = rules[0].clone();
                let last = rules.last().unwrap().clone();
                visual.update(|window, cx| {
                    panel.update(cx, |panel, cx| {
                        panel
                            .keyword_editor
                            .list_scroll
                            .set_offset(point(px(0.), px(0.)));
                        panel.content_scroll.set_offset(point(px(0.), px(0.)));
                        panel.edit_settings(
                            |settings| {
                                settings.theme_mode = mode;
                                settings.terminal.keyword_highlights.rules = rules;
                            },
                            cx,
                        );
                        crate::theme::apply_theme_mode(mode, window.appearance(), cx);
                    });
                });
                pump_runtime(&runtime, visual);
                for rule in [&first, &last] {
                    let selector = format!("keyword-rule-{}", rule.id);
                    scroll_until_visible(visual, &selector, "keyword-rule-list-viewport", -20.);
                    let button = target_geometry(visual, &selector).0;
                    let summary = visual.update(|window, _| {
                        window
                            .debug_selector_bounds(&format!("keyword-rule-summary-{}", rule.id))
                            .expect("keyword summary must be laid out")
                    });
                    assert!(
                        keyword_bounds_inside(summary, button),
                        "two-line summary {summary:?} must fit button {button:?}: {mode:?}, {window_size:?}, {count} rules"
                    );
                    let toggle =
                        target_geometry(visual, &format!("keyword-rule-enabled-{}", rule.id)).0;
                    assert!(
                        button.right() <= toggle.left(),
                        "summary must leave room for actions"
                    );
                    click(visual, &selector);
                    assert_keyword_session(visual, &panel, &rule.id, &rule.pattern);
                }
            }
        }
    }
}

#[gpui_kit::test]
fn keyword_rule_list_scrolls_to_last_without_hiding_save(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    let rules = (0..64)
        .map(|index| TerminalKeywordHighlightRule::new(format!("rule-{index:02}"), ""))
        .collect::<Vec<_>>();
    let last = format!("keyword-rule-{}", rules.last().unwrap().id);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| settings.terminal.keyword_highlights.rules = rules,
                cx,
            );
        })
    });
    draw(visual);
    let list_bounds = visual.update(|_, cx| panel.read(cx).keyword_editor.list_scroll.bounds());
    assert!(list_bounds.size.height > px(0.));
    for _ in 0..20 {
        visual.simulate_event(ScrollEvent {
            position: list_bounds.center(),
            delta: ScrollDelta::Lines(point(0., -20.)),
            ..Default::default()
        });
        draw(visual);
    }
    click(visual, &last);
    let save = target_geometry(visual, "keyword-save").0;
    let content = visual.update(|_, cx| panel.read(cx).content_scroll.bounds());
    assert!(
        bounds_within_viewport(save, content),
        "save button must remain inside settings viewport"
    );
}

fn import_keyword_preset(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    group: KeywordHighlightPresetGroupId,
) {
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.import_keyword_highlight_preset(group, window, cx);
        });
    });
}

#[gpui_kit::test]
fn keyword_empty_state_recommended_import_saves_log_levels(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    assert_rendered(visual, "keyword-empty-preset-recommended");
    click(visual, "keyword-empty-preset-recommended");
    pump_runtime(&runtime, visual);

    let (settings, saves) = repository.snapshot();
    let highlights = settings.terminal.keyword_highlights;
    assert_eq!(saves, 1);
    assert!(highlights.enabled);
    let patterns = highlights
        .rules
        .iter()
        .map(|rule| rule.pattern.as_str())
        .collect::<Vec<_>>();
    assert_eq!(patterns, vec!["ERROR", "FATAL", "WARN", "WARNING"]);
    assert!(highlights.rules.iter().all(|rule| rule.enabled));
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("successful import must expose local feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
    assert!(
        notice.message().contains('4'),
        "unexpected feedback: {notice:?}"
    );
    assert_rendered(visual, "keyword-preset-feedback");
    assert_not_rendered(visual, "keyword-empty-state");
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(window.simulate_next_frame(cx) > 0);
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
    assert!(visual.update(|window, cx| {
        panel
            .read(cx)
            .keyword_editor
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }));
}

#[gpui_kit::test]
fn keyword_repeated_preset_import_is_idempotent_without_extra_save(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-empty-preset-recommended");
    pump_runtime(&runtime, visual);
    let (before, saves_before) = repository.snapshot();
    assert_eq!(saves_before, 1);

    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::LogLevels);
    pump_runtime(&runtime, visual);
    let (after, saves_after) = repository.snapshot();
    assert_eq!(saves_after, saves_before);
    assert_eq!(
        after.terminal.keyword_highlights.rules,
        before.terminal.keyword_highlights.rules
    );
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("idempotent import must expose local feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Info(_)));
    assert!(
        notice.message().contains("already present"),
        "unexpected feedback: {notice:?}"
    );
}

#[gpui_kit::test]
fn keyword_preset_import_preserves_editing_and_parked_drafts(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    create_keyword_rule(&runtime, visual, "existing-rule", "", None);
    let existing_id = repository.snapshot().0.terminal.keyword_highlights.rules[0]
        .id
        .clone();
    select_saved_keyword(visual, &panel, &existing_id, "existing-rule", 8.);
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "parked-draft",
    );
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-rule-editor-viewport",
        8.,
        "active-new-draft",
    );
    let draft_id = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .expect("new rule draft must remain active")
            .draft
            .id
            .clone()
    });

    import_keyword_preset(
        visual,
        &panel,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    pump_runtime(&runtime, visual);

    assert_keyword_session(visual, &panel, &draft_id, "active-new-draft");
    let saved = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(saved.len(), 4);
    assert_eq!(saved[0].id, existing_id);
    assert_eq!(saved[0].pattern, "existing-rule");
    assert_eq!(saved[1].pattern, "Permission denied");
    let existing_selector = format!("keyword-rule-{existing_id}");
    scroll_until_visible(visual, &existing_selector, "keyword-rule-list-viewport", 8.);
    click(visual, &existing_selector);
    assert_keyword_session(visual, &panel, &existing_id, "parked-draft");
}

#[gpui_kit::test]
fn keyword_preset_capacity_rejection_is_atomic_and_explained(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    let rules = (0..63)
        .map(|index| TerminalKeywordHighlightRule::new(format!("limit-{index:02}"), ""))
        .collect::<Vec<_>>();
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| settings.terminal.keyword_highlights.rules = rules,
                cx,
            );
        });
    });
    pump_runtime(&runtime, visual);
    let (before, saves_before) = repository.snapshot();

    import_keyword_preset(
        visual,
        &panel,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    pump_runtime(&runtime, visual);
    let (after, saves_after) = repository.snapshot();
    assert_eq!(saves_after, saves_before);
    assert_eq!(
        after.terminal.keyword_highlights.rules,
        before.terminal.keyword_highlights.rules
    );
    assert_eq!(after.terminal.keyword_highlights.rules.len(), 63);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("capacity rejection must expose local feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Error(_)));
    assert!(
        notice.message().contains('3') && notice.message().contains('1'),
        "capacity feedback must include required and available counts: {notice:?}"
    );
    assert_rendered(visual, "keyword-preset-feedback");
}

#[gpui_kit::test]
fn keyword_preset_import_keeps_global_switch_off(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| settings.terminal.keyword_highlights.enabled = false,
                cx,
            );
        });
    });
    pump_runtime(&runtime, visual);
    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::HttpErrors);
    pump_runtime(&runtime, visual);
    let settings = repository.snapshot().0.terminal.keyword_highlights;
    assert!(!settings.enabled);
    assert_eq!(settings.rules.len(), 2);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("import feedback must survive disabled switch");
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
    assert!(
        notice.message().contains("global switch"),
        "feedback must mention disabled global switch: {notice:?}"
    );
}

#[gpui_kit::test]
fn keyword_preset_save_failure_can_retry_without_duplicates(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    repository.fail_next_settings_save();
    click(visual, "keyword-empty-preset-recommended");
    pump_runtime(&runtime, visual);

    assert_eq!(repository.save_attempt_count(), 1);
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("failed preset save must expose local feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Error(_)));
    assert!(
        notice.message().contains("not saved"),
        "unexpected feedback: {notice:?}"
    );
    assert_rendered(visual, "preferences-retry-save");
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .settings
            .as_ref()
            .expect("settings draft must remain loaded")
            .status()
            == crate::features::preferences::DraftStatus::Failed
    }));

    click(visual, "preferences-retry-save");
    pump_runtime(&runtime, visual);
    assert_eq!(repository.save_attempt_count(), 2);
    let (settings, saves) = repository.snapshot();
    assert_eq!(saves, 1);
    assert_eq!(settings.terminal.keyword_highlights.rules.len(), 4);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("retry success must update local feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
    assert!(
        notice.message().contains('4'),
        "unexpected feedback: {notice:?}"
    );
    assert_not_rendered(visual, "preferences-retry-save");
}

#[gpui_kit::test]
fn keyword_preset_retry_after_failure_and_new_group_overrides_notice(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    repository.fail_next_settings_save();
    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::LogLevels);
    pump_runtime(&runtime, visual);
    assert_eq!(repository.save_attempt_count(), 1);
    assert!(matches!(
        visual.update(|_, cx| panel.read(cx).keyword_preset_notice()),
        Some(KeywordPresetNotice::Error(_))
    ));

    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::LogLevels);
    draw(visual);
    assert_eq!(repository.save_attempt_count(), 1);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("idempotent feedback must override the prior failure");
    assert!(matches!(&notice, KeywordPresetNotice::Info(_)));
    assert!(
        notice.message().contains("already present"),
        "unexpected feedback: {notice:?}"
    );

    import_keyword_preset(
        visual,
        &panel,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    pump_runtime(&runtime, visual);
    assert_eq!(repository.save_attempt_count(), 2);
    let (settings, saves) = repository.snapshot();
    assert_eq!(saves, 1);
    assert_eq!(settings.terminal.keyword_highlights.rules.len(), 7);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("successful retry must expose completion feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
}

#[gpui_kit::test]
fn keyword_preset_notice_clears_on_cancel_and_reload(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-empty-preset-recommended");
    pump_runtime(&runtime, visual);
    let rule_id = repository.snapshot().0.terminal.keyword_highlights.rules[0]
        .id
        .clone();
    click(visual, &format!("keyword-rule-{rule_id}"));
    click(visual, "keyword-cancel");
    assert!(
        visual
            .update(|_, cx| panel.read(cx).keyword_preset_notice())
            .is_none()
    );

    import_keyword_preset(
        visual,
        &panel,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    pump_runtime(&runtime, visual);
    assert!(matches!(
        visual.update(|_, cx| panel.read(cx).keyword_preset_notice()),
        Some(KeywordPresetNotice::Success(_))
    ));
    {
        let mut state = repository.state.lock().expect("test repository state");
        state.settings.theme_mode =
            if state.settings.theme_mode == dustterm_application::preferences::ThemeMode::Dark {
                dustterm_application::preferences::ThemeMode::Light
            } else {
                dustterm_application::preferences::ThemeMode::Dark
            };
        state.revision = Some(ConfigRevision::from_sha256(
            "preset-reload-settings".to_owned(),
        ));
    }
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| panel.sync_from_peer_window(cx));
    });
    pump_runtime(&runtime, visual);
    assert!(
        visual
            .update(|_, cx| panel.read(cx).keyword_preset_notice())
            .is_none()
    );
}

#[gpui_kit::test]
fn keyword_preset_conflict_readback_preserves_rules_and_confirms_success(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    repository
        .state
        .lock()
        .expect("test repository state")
        .revision = Some(ConfigRevision::from_sha256(
        "preset-conflict-settings".to_owned(),
    ));
    repository.fail_next_settings_read();
    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::LogLevels);
    pump_runtime(&runtime, visual);
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .settings
            .as_ref()
            .expect("settings draft must remain loaded")
            .status()
            == crate::features::preferences::DraftStatus::ExternalConflict
    }));
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("conflict state must keep preset feedback visible");
    assert!(matches!(&notice, KeywordPresetNotice::Warning(_)));
    assert!(
        notice.message().contains("externally"),
        "unexpected conflict feedback: {notice:?}"
    );
    assert_rendered(visual, "preferences-read-back-settings");

    click(visual, "preferences-read-back-settings");
    pump_runtime(&runtime, visual);
    let settings = repository.snapshot().0.terminal.keyword_highlights;
    assert_eq!(settings.rules.len(), 4);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("readback confirmation must expose completion feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
}

#[gpui_kit::test]
fn keyword_preset_failed_import_reports_persisted_added_after_draft_delete(
    app: &mut TestAppContext,
) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    repository.fail_next_settings_save();
    click(visual, "keyword-empty-preset-recommended");
    pump_runtime(&runtime, visual);
    assert_eq!(repository.save_attempt_count(), 1);
    assert!(
        repository
            .snapshot()
            .0
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    );

    let draft_rules = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings
            .as_ref()
            .expect("failed save keeps the draft")
            .value()
            .terminal
            .keyword_highlights
            .rules
            .clone()
    });
    assert_eq!(draft_rules.len(), 4);
    let removed_id = draft_rules[0].id.clone();
    let removed_selector = format!("keyword-rule-{removed_id}");
    scroll_until_visible(visual, &removed_selector, "keyword-rule-list-viewport", 8.);
    click(visual, &removed_selector);
    click(visual, "keyword-delete");
    pump_runtime(&runtime, visual);

    let saved_rules = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(saved_rules.len(), 3);
    assert!(saved_rules.iter().all(|rule| rule.id != removed_id));
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect(
            "successful save after deleting one draft rule must still confirm persisted additions",
        );
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
    assert!(
        notice.message().contains('3') && !notice.message().contains('4'),
        "feedback must report the 3 rules actually persisted: {notice:?}"
    );
}

#[gpui_kit::test]
fn keyword_preset_failed_import_with_removed_additions_never_reports_success(
    app: &mut TestAppContext,
) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    repository.fail_next_settings_save();
    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::LogLevels);
    pump_runtime(&runtime, visual);
    assert_eq!(repository.save_attempt_count(), 1);
    assert!(matches!(
        visual.update(|_, cx| panel.read(cx).keyword_preset_notice()),
        Some(KeywordPresetNotice::Error(_))
    ));

    let added_ids = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings
            .as_ref()
            .expect("failed save keeps the draft")
            .value()
            .terminal
            .keyword_highlights
            .rules
            .iter()
            .map(|rule| rule.id.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(added_ids.len(), 4);
    for id in &added_ids {
        let selector = format!("keyword-rule-{id}");
        scroll_until_visible(visual, &selector, "keyword-rule-list-viewport", 8.);
        click(visual, &selector);
        click(visual, "keyword-delete");
    }
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .settings
            .as_ref()
            .expect("settings draft must remain loaded")
            .value()
            .terminal
            .keyword_highlights
            .rules
            .is_empty()
    }));

    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.edit_settings(
                |settings| {
                    settings.terminal.confirm_close_tab = !settings.terminal.confirm_close_tab;
                },
                cx,
            );
        });
    });
    pump_runtime(&runtime, visual);
    let (saved, _) = repository.snapshot();
    assert!(saved.terminal.keyword_highlights.rules.is_empty());
    assert!(repository.save_attempt_count() >= 2);
    let notice = visual.update(|_, cx| panel.read(cx).keyword_preset_notice());
    assert!(
        notice.is_none(),
        "a successful save with zero remaining additions must not report preset success: {notice:?}"
    );
}

#[gpui_kit::test]
fn keyword_preset_disabled_switch_notice_disappears_after_enabling(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-highlights-enabled");
    pump_runtime(&runtime, visual);
    assert!(!repository.snapshot().0.terminal.keyword_highlights.enabled);

    import_keyword_preset(visual, &panel, KeywordHighlightPresetGroupId::HttpErrors);
    pump_runtime(&runtime, visual);
    let notice = visual
        .update(|_, cx| panel.read(cx).keyword_preset_notice())
        .expect("disabled-switch import must show local feedback");
    assert!(matches!(&notice, KeywordPresetNotice::Success(_)));
    assert!(
        notice.message().contains("global switch"),
        "disabled switch must be explained: {notice:?}"
    );

    click(visual, "keyword-highlights-enabled");
    pump_runtime(&runtime, visual);
    assert!(repository.snapshot().0.terminal.keyword_highlights.enabled);
    let notice = visual.update(|_, cx| panel.read(cx).keyword_preset_notice());
    assert!(
        notice.is_none(),
        "enabling the switch must clear the stale disabled-switch notice: {notice:?}"
    );
    assert_rendered(visual, "keyword-preset-feedback");
}

#[gpui_kit::test]
fn keyword_preset_menu_opens_in_toolbar(app: &mut TestAppContext) {
    let (runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-empty-new");
    pump_runtime(&runtime, visual);
    assert_rendered(visual, "keyword-preset-menu");
    click(visual, "keyword-preset-menu");
    draw(visual);
    assert!(
        crate::focus_trap_tests::popup_menu_open(visual),
        "preset dropdown must use the shared popup menu surface"
    );
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .is_some_and(|session| session.is_new)
    }));
}
