
use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    ElementId, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext,
    base::test_support::find, px, size,
};
use dustterm_application::data_migration::{
    DataMigrationBlocker, DataMigrationInspection, DataMigrationIssue, DataMigrationReadiness,
    DataMigrationSubsystem, RecoveryAction, RecoveryImpact,
    StartupDisposition,
};

use super::{
    StartupRecoveryBusyState, StartupRecoveryDataState, StartupRecoveryEvent,
    StartupRecoveryPresentation, StartupRecoveryView, presentation,
};

fn inspection(
    blockers: Vec<DataMigrationBlocker>,
    issues: Vec<DataMigrationIssue>,
    available_actions: Vec<RecoveryAction>,
) -> DataMigrationInspection {
    let empty = blockers.is_empty() && issues.is_empty();
    DataMigrationInspection {
        readiness: if empty {
            DataMigrationReadiness::Current
        } else {
            DataMigrationReadiness::Blocked
        },
        data_format: Some(9),
        migration_contract: Some(5),
        blockers,
        notices: Vec::new(),
        recovery_pending: false,
        disposition: if empty {
            StartupDisposition::Ready
        } else {
            StartupDisposition::RecoveryRequired
        },
        issues,
        available_actions,
    }
}

fn presentation(
    inspection: Option<DataMigrationInspection>,
    allow_backup_and_initialize: bool,
) -> StartupRecoveryPresentation {
    StartupRecoveryPresentation {
        data_root_display: "~/.dustterm".into(),
        inspection,
        headline_error: None,
        diagnostic_json: "{\n  \"safe\": true\n}".into(),
        allow_backup_and_initialize,
        data_state: StartupRecoveryDataState::Untouched,
        allow_isolated_workspace: false,
        preferred_theme_mode: None,
        preferred_language: None,
    }
}

fn is_untouched_reassurance(reassurance: &gpui_kit::SharedString) -> bool {
    reassurance.as_ref() == "Original files have not been modified and remain intact in the data folder."
        || reassurance.as_ref()
            == "Original files have not been modified and remain intact in the data folder."
}

fn assert_reassurance(reassurance: &gpui_kit::SharedString) {
    assert!(
        is_untouched_reassurance(reassurance),
        "unexpected reassurance: {reassurance:?}"
    );
}

fn click(visual: &mut VisualTestContext, id: &str) {
    let element_id: ElementId = id.to_owned().into();
    let position = visual.update(|window, app| {
        window.draw(app).clear(app);
        find(window, &[], &element_id)
            .unwrap_or_else(|| panic!("expected visible control {id}"))
            .bounds()
            .center()
    });
    visual.simulate_click(position, Default::default());
    visual.run_until_parked();
}

fn press_enter(visual: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").expect("enter key parses");
    visual.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(KeyUpEvent { keystroke });
}

fn visible(visual: &mut VisualTestContext, id: &str) -> bool {
    let element_id: ElementId = id.to_owned().into();
    visual.update(|window, app| {
        window.draw(app).clear(app);
        find(window, &[], &element_id).is_some()
    })
}

#[test]
fn primary_and_secondary_actions_respect_recommendation_and_backup_guard() {
    let issue = DataMigrationIssue {
        code: "future_data_format".into(),
        subsystem: DataMigrationSubsystem::FormatMarker,
        impact: RecoveryImpact::RootProtected,
        relative_path: None,
        auto_recoverable: false,
        detail: None,
        suggested_actions: vec![RecoveryAction::BackupAndInitialize],
    };
    let mut allow_backup = presentation(
        Some(inspection(
            Vec::new(),
            vec![issue.clone()],
            vec![
                RecoveryAction::BackupAndInitialize,
                RecoveryAction::OpenIsolatedWorkspace,
            ],
        )),
        true,
    );
    allow_backup.allow_isolated_workspace = true;
    assert_eq!(
        presentation::primary_action(&allow_backup),
        RecoveryAction::BackupAndInitialize
    );
    let secondary =
        presentation::secondary_actions(&allow_backup, RecoveryAction::BackupAndInitialize);
    assert_eq!(
        secondary,
        vec![
            RecoveryAction::Exit,
            RecoveryAction::Retry,
            RecoveryAction::OpenIsolatedWorkspace,
        ]
    );

    allow_backup.allow_backup_and_initialize = false;
    assert_eq!(
        presentation::primary_action(&allow_backup),
        RecoveryAction::OpenIsolatedWorkspace
    );
    let secondary =
        presentation::secondary_actions(&allow_backup, RecoveryAction::OpenIsolatedWorkspace);
    assert_eq!(
        secondary,
        vec![RecoveryAction::Exit, RecoveryAction::Retry],
    );

    let mut inspect_failed = presentation(None, true);
    inspect_failed.allow_isolated_workspace = true;
    assert_eq!(
        presentation::primary_action(&inspect_failed),
        RecoveryAction::Retry
    );
    let secondary = presentation::secondary_actions(&inspect_failed, RecoveryAction::Retry);
    assert_eq!(
        secondary,
        vec![
            RecoveryAction::Exit,
            RecoveryAction::OpenIsolatedWorkspace,
            RecoveryAction::BackupAndInitialize,
        ]
    );
}

#[test]
fn data_state_copy_never_claims_untouched_after_mutation() {
    let mut presentation = presentation(None, false);
    let untouched = presentation::headline(&presentation);
    assert_reassurance(&untouched.reassurance);

    let backup_location = r"C:\Users\kong\.dustterm-recovery\20261219T000000Z";
    presentation.data_state = StartupRecoveryDataState::PartialMutation {
        backup_location: Some(backup_location.into()),
    };
    let partial = presentation::headline(&presentation);
    assert!(!is_untouched_reassurance(&partial.reassurance));
    assert!(partial.reassurance.contains(backup_location));
    assert!(partial.body.contains("intermediate"));
    presentation.inspection = Some(inspection(
        vec![DataMigrationBlocker::FutureDataFormat { data_format: 9 }],
        Vec::new(),
        Vec::new(),
    ));
    let partial_status = presentation::status_summary(&presentation).to_string();
    assert!(!partial_status.contains("original files are preserved"));

    presentation.data_state = StartupRecoveryDataState::PartialMutation {
        backup_location: None,
    };
    let unknown_location = presentation::headline(&presentation);
    assert!(!is_untouched_reassurance(&unknown_location.reassurance));
    assert!(!unknown_location.reassurance.contains(backup_location));

    let backup_name = ".dustterm-backup-20261219T000000Z";
    presentation.data_state = StartupRecoveryDataState::PreviousRootBackedUp {
        backup_directory_name: backup_name.into(),
    };
    let backed_up = presentation::headline(&presentation);
    assert!(!is_untouched_reassurance(&backed_up.reassurance));
    assert!(backed_up.reassurance.contains(backup_name));
    assert!(backed_up.body.contains("backup"));
    let backed_up_status = presentation::status_summary(&presentation).to_string();
    assert!(!backed_up_status.contains("original files are preserved"));
}

#[test]
fn isolated_workspace_is_offered_when_allowed_even_if_inspection_omits_it() {
    let mut presentation = presentation(
        Some(inspection(
            Vec::new(),
            Vec::new(),
            vec![RecoveryAction::Retry, RecoveryAction::OpenDataDirectory],
        )),
        false,
    );
    presentation.allow_isolated_workspace = true;
    let primary = presentation::primary_action(&presentation);
    let secondary = presentation::secondary_actions(&presentation, primary);
    assert!(secondary.contains(&RecoveryAction::OpenIsolatedWorkspace));
    assert!(!secondary.contains(&RecoveryAction::BackupAndInitialize));

    presentation.allow_isolated_workspace = false;
    let primary = presentation::primary_action(&presentation);
    let secondary = presentation::secondary_actions(&presentation, primary);
    assert!(!secondary.contains(&RecoveryAction::OpenIsolatedWorkspace));
}

#[test]
fn technical_details_translate_blockers_and_sanitize_paths() {
    let blocked = inspection(
        vec![
            DataMigrationBlocker::PendingLegacyTransaction {
                relative_path: "../../escape".into(),
            },
            DataMigrationBlocker::ManagedDataInvalid {
                relative_path: "snippets/bad.toml".into(),
            },
        ],
        Vec::new(),
        Vec::new(),
    );
    let rows = presentation::issue_rows(&blocked);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].relative_path, None);
    assert_eq!(rows[1].relative_path.as_deref(), Some("snippets/bad.toml"));
    for row in &rows {
        assert!(!row.description.is_empty());
        assert!(!row.description.contains("PendingLegacyTransaction"));
        assert!(!row.description.contains("ManagedDataInvalid"));
    }

    let unknown_issue = DataMigrationIssue {
        code: "internal_secret_code".into(),
        subsystem: DataMigrationSubsystem::Configuration,
        impact: RecoveryImpact::FeatureUnavailable,
        relative_path: Some("C:\\absolute\\path.json".into()),
        auto_recoverable: false,
        detail: Some("raw internal detail".into()),
        suggested_actions: Vec::new(),
    };
    let description = presentation::issue_description(&unknown_issue);
    assert!(!description.is_empty());
    assert!(!description.contains("internal_secret_code"));
    assert_eq!(
        presentation::sanitize_relative_path("C:\\absolute\\path.json"),
        None
    );
    assert_eq!(
        presentation::sanitize_relative_path("data/command.sqlite").as_deref(),
        Some("data/command.sqlite")
    );

    let mut presentation = presentation(
        Some(inspection(Vec::new(), vec![unknown_issue], Vec::new())),
        true,
    );
    let headline = presentation::headline(&presentation);
    assert_eq!(headline.tone, presentation::RecoveryTone::Warning);
    assert!(!headline.title.contains("internal_secret_code"));
    assert_reassurance(&headline.reassurance);
    let status = presentation::status_summary(&presentation).to_string();
    assert!(!status.contains("Migration contract"));
    assert!(!status.contains("Data format 9"));
    let technical = presentation::technical_summary(
        presentation
            .inspection
            .as_ref()
            .expect("inspection fixture"),
    )
    .to_string();
    // Other tests may switch the shared interface language, so only the numbers are compared.
    assert!(technical.contains('5'));
    assert!(technical.contains('9'));
    presentation.inspection = None;
    presentation.headline_error = Some("The folder is Busy.".into());
    let headline = presentation::headline(&presentation);
    assert_eq!(headline.tone, presentation::RecoveryTone::Error);
    assert!(headline.body.contains("Busy"));
    assert_reassurance(&headline.reassurance);
}

#[gpui_kit::test]
fn backup_requires_inline_confirmation_and_escape_cancels(app: &mut TestAppContext) {
    app.update(crate::init);
    let issue = DataMigrationIssue {
        code: "future_data_format".into(),
        subsystem: DataMigrationSubsystem::FormatMarker,
        impact: RecoveryImpact::RootProtected,
        relative_path: None,
        auto_recoverable: false,
        detail: None,
        suggested_actions: vec![RecoveryAction::BackupAndInitialize],
    };
    let (view, visual) = app.add_window_view(|window, cx| {
        StartupRecoveryView::new(
            presentation(
                Some(inspection(
                    Vec::new(),
                    vec![issue],
                    vec![
                        RecoveryAction::BackupAndInitialize,
                        RecoveryAction::OpenIsolatedWorkspace,
                    ],
                )),
                true,
            ),
            window,
            cx,
        )
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let _subscription = visual.update(|_, app| {
        let events = events.clone();
        app.subscribe(&view, move |_, event: &StartupRecoveryEvent, _| {
            events.borrow_mut().push(event.clone());
        })
    });
    visual.simulate_resize(size(px(860.), px(720.)));
    visual.update(|window, app| {
        window.activate_window();
        window.draw(app).clear(app);
        assert!(
            window.focused(app).is_some(),
        );
    });
    visual.run_until_parked();

    press_enter(visual);
    visual.run_until_parked();
    assert!(
        view.read_with(visual, |view, _| view.is_backup_confirmation_open()),
    );
    assert!(events.borrow().is_empty());
    assert!(visible(visual, "startup-recovery-backup-confirm"));

    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!view.read_with(visual, |view, _| view.is_backup_confirmation_open()));
    assert!(events.borrow().is_empty());
    assert!(!visible(visual, "startup-recovery-backup-confirm"));

    click(visual, "startup-recovery-action-backup");
    assert!(view.read_with(visual, |view, _| view.is_backup_confirmation_open()));
    click(visual, "startup-recovery-backup-confirm");
    assert!(matches!(
        events.borrow().as_slice(),
        [StartupRecoveryEvent::ActionRequested(
            RecoveryAction::BackupAndInitialize
        )]
    ));
}

#[gpui_kit::test]
fn secondary_backup_trigger_regets_focus_on_cancel_and_escape(app: &mut TestAppContext) {
    app.update(crate::init);
    let (view, visual) = app.add_window_view(|window, cx| {
        StartupRecoveryView::new(presentation(None, true), window, cx)
    });
    visual.simulate_resize(size(px(860.), px(720.)));
    visual.run_until_parked();
    assert!(visible(visual, "startup-recovery-action-backup"));
    view.read_with(visual, |view, _| {
        assert_ne!(
            presentation::primary_action(view.presentation()),
            RecoveryAction::BackupAndInitialize
        );
    });
    let trigger = view.read_with(visual, |view, _| view.backup_trigger_focus_handle.clone());

    click(visual, "startup-recovery-action-backup");
    assert!(view.read_with(visual, |view, _| view.is_backup_confirmation_open()));
    click(visual, "startup-recovery-backup-cancel");
    let focused = visual.update(|window, app| window.focused(app));
    assert_eq!(focused.as_ref(), Some(&trigger));

    click(visual, "startup-recovery-action-backup");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let focused = visual.update(|window, app| window.focused(app));
    assert_eq!(focused.as_ref(), Some(&trigger));
}

#[gpui_kit::test]
fn long_inline_feedback_scrolls_without_moving_footer(app: &mut TestAppContext) {
    app.update(crate::init);
    let (view, visual) = app.add_window_view(|window, cx| {
        StartupRecoveryView::new(presentation(None, false), window, cx)
    });
    visual.simulate_resize(size(px(820.), px(640.)));
    visual.run_until_parked();
    let footer_before = visual.update(|window, app| {
        window.draw(app).clear(app);
        window
            .debug_selector_bounds("startup-recovery-footer")
            .expect("footer is laid out")
    });

    let long_message = format!("{}{}", "Retry failed:", "x".repeat(600));
    view.update(visual, |view, cx| {
        view.set_inline_feedback(
            Some(super::StartupRecoveryFeedback::error(long_message)),
            cx,
        );
    });
    visual.run_until_parked();
    let (feedback_height, footer_after) = visual.update(|window, app| {
        window.draw(app).clear(app);
        (
            window
                .debug_selector_bounds("startup-recovery-feedback-slot")
                .expect("feedback slot is laid out")
                .size
                .height,
            window
                .debug_selector_bounds("startup-recovery-footer")
                .expect("footer is laid out"),
        )
    });
    assert!(
        feedback_height <= px(64.),
        "feedback slot must stay bounded, got {feedback_height:?}"
    );
    assert!(
        (footer_after.origin.y - footer_before.origin.y).abs() <= px(1.),
        "long feedback moved the footer: before={footer_before:?}, after={footer_after:?}"
    );
}

#[gpui_kit::test]
fn diagnostics_copy_details_disclosure_and_bounded_block(app: &mut TestAppContext) {
    app.update(crate::init);
    let presentation = presentation(
        Some(inspection(
            vec![DataMigrationBlocker::FutureDataFormat { data_format: 9 }],
            Vec::new(),
            Vec::new(),
        )),
        true,
    );
    let (view, visual) =
        app.add_window_view(|window, cx| StartupRecoveryView::new(presentation, window, cx));
    visual.simulate_resize(size(px(820.), px(640.)));
    visual.run_until_parked();

    assert!(!view.read_with(visual, |view, _| view.is_details_expanded()));
    assert!(!visible(visual, "startup-recovery-diagnostic"));

    click(visual, "startup-recovery-details-toggle");
    assert!(view.read_with(visual, |view, _| view.is_details_expanded()));
    assert!(visual.update(|window, app| {
        window.draw(app).clear(app);
        window
            .debug_selector_bounds("startup-recovery-technical-summary")
            .is_some()
    }));
    let diagnostic_height = visual.update(|window, app| {
        window.draw(app).clear(app);
        window
            .debug_selector_bounds("startup-recovery-diagnostic")
            .expect("expanded diagnostic block is laid out")
            .size
            .height
    });
    assert!(
        diagnostic_height <= px(192.),
        "diagnostic block must stay bounded at default rem, got {diagnostic_height:?}"
    );

    click(visual, "startup-recovery-copy-diagnostics");
    let clipboard = visual.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(clipboard.as_deref(), Some("{\n  \"safe\": true\n}"));
    assert!(view.read_with(visual, |view, _| view.copied));

    click(visual, "startup-recovery-details-toggle");
    assert!(!view.read_with(visual, |view, _| view.is_details_expanded()));
    assert!(!visible(visual, "startup-recovery-diagnostic"));
}

#[gpui_kit::test]
fn busy_state_blocks_reentrant_actions_and_feedback_is_stable(app: &mut TestAppContext) {
    app.update(crate::init);
    let presentation = presentation(
        Some(inspection(
            vec![DataMigrationBlocker::CorruptMigrationJournal],
            Vec::new(),
            Vec::new(),
        )),
        true,
    );
    let (view, visual) =
        app.add_window_view(|window, cx| StartupRecoveryView::new(presentation, window, cx));
    let events = Rc::new(RefCell::new(Vec::new()));
    let _subscription = visual.update(|_, app| {
        let events = events.clone();
        app.subscribe(&view, move |_, event: &StartupRecoveryEvent, _| {
            events.borrow_mut().push(event.clone());
        })
    });
    visual.simulate_resize(size(px(820.), px(640.)));
    visual.run_until_parked();

    view.update(visual, |view, cx| {
        view.set_inline_feedback(
            Some(super::StartupRecoveryFeedback::error("Test text 3")),
            cx,
        );
        view.set_busy(StartupRecoveryBusyState::Retrying, cx);
    });
    assert!(view.read_with(visual, |view, _| view.inline_feedback().is_none()));
    click(visual, "startup-recovery-action-retry");
    assert!(events.borrow().is_empty());

    view.update(visual, |view, cx| {
        view.set_busy(StartupRecoveryBusyState::Idle, cx);
        view.set_inline_feedback(
            Some(super::StartupRecoveryFeedback::error("Test text 3")),
            cx,
        );
    });
    visual.run_until_parked();
    click(visual, "startup-recovery-action-retry");
    assert!(matches!(
        events.borrow().as_slice(),
        [StartupRecoveryEvent::ActionRequested(RecoveryAction::Retry)]
    ));
}

#[gpui_kit::test]
fn small_window_keeps_recovery_controls_reachable(app: &mut TestAppContext) {
    app.update(crate::init);
    let presentation = presentation(
        Some(inspection(
            vec![DataMigrationBlocker::UnknownNonEmptyRoot],
            Vec::new(),
            Vec::new(),
        )),
        false,
    );
    let (view, visual) =
        app.add_window_view(|window, cx| StartupRecoveryView::new(presentation, window, cx));
    visual.simulate_resize(size(px(380.), px(320.)));
    visual.run_until_parked();
    assert!(visible(visual, "startup-recovery-action-retry"));
    assert!(visible(visual, "startup-recovery-action-exit"));
    assert!(!visible(visual, "startup-recovery-action-backup"));
    let _ = view;
}

#[gpui_kit::test]
fn appearance_modes_reuse_the_same_recovery_view(app: &mut TestAppContext) {
    use gpui_kit::component::Theme as KitTheme;
    use dustterm_application::preferences::{AppColorScheme, ThemeMode};

    app.update(crate::init);
    let (view, visual) = app.add_window_view(|window, cx| {
        StartupRecoveryView::new(presentation(None, false), window, cx)
    });
    visual.run_until_parked();
    let entity_id = view.entity_id();
    for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
        visual.update(|window, cx| {
            view.update(cx, |_, cx| {
                crate::theme::apply_app_theme(
                    mode,
                    AppColorScheme::Dustterm,
                    window.appearance(),
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            assert!(cx.try_global::<KitTheme>().is_some());
        });
    }
    assert_eq!(view.entity_id(), entity_id);
}
