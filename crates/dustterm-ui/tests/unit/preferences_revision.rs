
use super::{
    PreferencesPanel, SettingsRevisionAction, merge_json_value, merge_settings_snapshot,
    unknown_settings_readback_matches,
};
use crate::features::preferences::{ConfigDraft, DraftSnapshot, DraftStatus};
use dustterm_application::preferences::SettingsSnapshot;
use dustterm_domain::preferences::ConfigRevision;

#[test]
fn settings_watcher_echo_preserves_later_draft_and_external_revision_conflicts() {
    let saved_revision = ConfigRevision::from_sha256("saved-light".to_owned());
    let external_revision = ConfigRevision::from_sha256("external-write".to_owned());
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: "light".to_owned(),
        revision: Some(saved_revision.clone()),
    });
    draft.replace_value("system".to_owned()).unwrap();

    let echo = PreferencesPanel::settings_revision_action(
        Some(draft.status()),
        draft.is_dirty(),
        false,
        draft.revision().as_ref(),
        Some(&saved_revision),
    );
    assert_eq!(echo, SettingsRevisionAction::SelfWriteEcho);
    assert_eq!(draft.status(), DraftStatus::Ready);
    assert_eq!(draft.value(), "system");
    assert!(draft.is_dirty());

    let external = PreferencesPanel::settings_revision_action(
        Some(draft.status()),
        draft.is_dirty(),
        false,
        draft.revision().as_ref(),
        Some(&external_revision),
    );
    assert_eq!(external, SettingsRevisionAction::ExternalConflict);
    assert!(draft.mark_external_change());
    assert_eq!(draft.status(), DraftStatus::ExternalConflict);
    assert_eq!(draft.value(), "system");
    assert!(draft.is_dirty());
}

#[test]
fn settings_watcher_preserves_inflight_unknown_and_read_only_snapshots() {
    let base_revision = ConfigRevision::from_sha256("base".to_owned());
    let changed_revision = ConfigRevision::from_sha256("later".to_owned());
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: "base".to_owned(),
        revision: Some(base_revision.clone()),
    });
    draft.replace_value("local".to_owned()).unwrap();
    draft.begin_save().unwrap();

    let saving = PreferencesPanel::settings_revision_action(
        Some(draft.status()),
        draft.is_dirty(),
        false,
        draft.revision().as_ref(),
        Some(&changed_revision),
    );
    assert_eq!(saving, SettingsRevisionAction::Preserve);
    assert_eq!(draft.status(), DraftStatus::Saving);
    draft.save_outcome_unknown().unwrap();

    let unknown = PreferencesPanel::settings_revision_action(
        Some(draft.status()),
        draft.is_dirty(),
        false,
        draft.revision().as_ref(),
        Some(&changed_revision),
    );
    assert_eq!(unknown, SettingsRevisionAction::Preserve);
    assert_eq!(draft.status(), DraftStatus::OutcomeUnknown);
    assert_eq!(draft.value(), "local");

    let readonly = PreferencesPanel::settings_revision_action(
        Some(DraftStatus::Ready),
        false,
        true,
        Some(&base_revision),
        Some(&changed_revision),
    );
    assert_eq!(readonly, SettingsRevisionAction::ReadOnlyChanged);
}

#[test]
fn settings_three_way_merge_rebases_remote_fields_and_keeps_local_conflicts() {
    let baseline = serde_json::json!({
        "theme": "dark",
        "terminal": {"font": "A", "size": 14},
        "rules": [{"pattern": "old"}]
    });
    let local = serde_json::json!({
        "theme": "dark",
        "terminal": {"font": "B", "size": 14},
        "rules": [{"pattern": "local"}]
    });
    let remote = serde_json::json!({
        "theme": "light",
        "terminal": {"font": "remote", "size": 16},
        "rules": [{"pattern": "remote"}]
    });

    assert_eq!(
        merge_json_value(&baseline, &local, &remote),
        serde_json::json!({
            "theme": "light",
            "terminal": {"font": "B", "size": 16},
            "rules": [{"pattern": "local"}]
        })
    );
}

#[test]
fn settings_three_way_merge_takes_remote_for_untouched_arrays() {
    let baseline = serde_json::json!({"rules": ["old"]});
    let local = baseline.clone();
    let remote = serde_json::json!({"rules": ["new"]});

    assert_eq!(merge_json_value(&baseline, &local, &remote), remote);
}

#[test]
fn settings_snapshot_three_way_merge_preserves_independent_typed_edits() {
    let baseline = SettingsSnapshot::default();
    let mut local = baseline.clone();
    local.terminal.font_family = "Cascadia Mono".to_owned();
    let mut remote = baseline.clone();
    remote.theme_mode = crate::features::preferences::ThemeMode::Light;

    let merged = merge_settings_snapshot(&baseline, &local, &remote)
        .expect("typed settings should serialize and deserialize for field merging");
    assert_eq!(merged.theme_mode, remote.theme_mode);
    assert_eq!(merged.terminal.font_family, local.terminal.font_family);
}

#[test]
fn unknown_settings_readback_requires_full_snapshot_equality() {
    let submitted = SettingsSnapshot::default();
    assert!(unknown_settings_readback_matches(
        &submitted,
        &submitted.clone()
    ));

    let mut changed = submitted.clone();
    changed.background_enabled = true;
    assert!(!unknown_settings_readback_matches(&submitted, &changed));
}

#[test]
fn app_color_scheme_rebase_preserves_local_and_external_independent_changes() {
    use dustterm_application::preferences::{AppColorScheme, TerminalColorScheme, ThemeMode};

    let baseline = SettingsSnapshot::default();
    let mut local = baseline.clone();
    local.app_color_scheme = AppColorScheme::Fleet;
    let mut remote = baseline.clone();
    remote.app_color_scheme = AppColorScheme::Claude;
    remote.theme_mode = ThemeMode::Light;
    remote.terminal.light_color_scheme = TerminalColorScheme::Solarized;

    let merged = merge_settings_snapshot(&baseline, &local, &remote).unwrap();
    assert_eq!(merged.app_color_scheme, AppColorScheme::Fleet);
    assert_eq!(merged.theme_mode, ThemeMode::Light);
    assert_eq!(
        merged.terminal.light_color_scheme,
        TerminalColorScheme::Solarized
    );

    let unedited = merge_settings_snapshot(&baseline, &baseline, &remote).unwrap();
    assert_eq!(unedited.app_color_scheme, AppColorScheme::Claude);
}

#[test]
fn app_color_scheme_unknown_outcome_requires_exact_readback() {
    use dustterm_application::preferences::AppColorScheme;

    let submitted = SettingsSnapshot {
        app_color_scheme: AppColorScheme::Xcode,
        ..SettingsSnapshot::default()
    };
    let old = SettingsSnapshot::default();
    assert!(!unknown_settings_readback_matches(&submitted, &old));
    assert!(unknown_settings_readback_matches(
        &submitted,
        &submitted.clone()
    ));
}

mod profile_watcher {
    use super::*;
    use std::{
        cell::RefCell,
        collections::BTreeMap,
        ffi::OsString,
        rc::Rc,
        sync::{Arc, Mutex},
    };

    use crate::features::preferences::panel::{PreferencesPanelServices, PreferencesSection};
    use async_trait::async_trait;
    use gpui_kit::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
    use dustterm_application::{
        AppError, AppResult, ApplicationTaskExecutor,
        preferences::{
            ConfigurationRepository, DefaultLocalShellProvider, PreferencesService, ProfileDraft,
            ProfileRepository, ProfileRevision, ProfileService, SettingsRepository,
            VersionedProfile, VersionedSettings,
        },
    };
    use dustterm_domain::{
        preferences::{
            ConfigDocument, ConfigDocumentPath, ConfigurationMode, ConfigurationRecoveryState,
            TerminalProfile,
        },
        sessions::LocalSessionTarget,
    };
    use tokio::runtime::{Builder, Runtime};

    struct Repository(Mutex<Vec<VersionedProfile>>);

    #[async_trait]
    impl SettingsRepository for Repository {
        async fn load_settings(&self) -> AppResult<VersionedSettings> {
            Ok(VersionedSettings {
                settings: SettingsSnapshot::default(),
                revision: None,
            })
        }
        async fn save_settings(
            &self,
            _: SettingsSnapshot,
            _: Option<ConfigRevision>,
        ) -> AppResult<VersionedSettings> {
            Err(AppError::unsupported("test does not save settings"))
        }
    }

    #[async_trait]
    impl ConfigurationRepository for Repository {
        fn recovery_state(&self) -> ConfigurationRecoveryState {
            ConfigurationRecoveryState {
                mode: ConfigurationMode::ReadWrite,
                issues: Vec::new(),
            }
        }
        async fn read(&self, _: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
            Err(AppError::unsupported("test does not read documents"))
        }
        async fn write(
            &self,
            _: ConfigDocumentPath,
            _: String,
            _: Option<ConfigRevision>,
        ) -> AppResult<ConfigRevision> {
            Err(AppError::unsupported("test does not write documents"))
        }
    }

    #[async_trait]
    impl ProfileRepository for Repository {
        async fn list_profiles(&self) -> AppResult<Vec<TerminalProfile>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.profile.clone())
                .collect())
        }
        async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn get_profile(&self, id: &str) -> AppResult<Option<VersionedProfile>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|row| row.profile.id == id)
                .cloned())
        }
        async fn save_profile(
            &self,
            _: ProfileDraft,
            _: Option<ConfigRevision>,
        ) -> AppResult<VersionedProfile> {
            Err(AppError::unsupported("test does not save profiles"))
        }
        async fn delete_profile(&self, _: &str, _: ConfigRevision) -> AppResult<bool> {
            Err(AppError::unsupported("test does not delete profiles"))
        }
        async fn set_default_profile(
            &self,
            _: &str,
            _: Vec<ProfileRevision>,
        ) -> AppResult<VersionedProfile> {
            Err(AppError::unsupported("test does not change defaults"))
        }
    }

    struct DefaultShell;
    impl DefaultLocalShellProvider for DefaultShell {
        fn resolve_default(&self) -> AppResult<LocalSessionTarget> {
            Ok(LocalSessionTarget {
                program: OsString::from("test-shell"),
                args: Vec::new(),
                working_directory: None,
                environment: BTreeMap::new(),
            })
        }
    }

    fn profile(id: &str, revision: &str, is_default: bool) -> VersionedProfile {
        VersionedProfile {
            profile: TerminalProfile {
                icon: None,
                id: id.into(),
                name: format!("Profile {id}"),
                shell: "cmd.exe".into(),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                is_default,
                sidebar_group_id: None,
                sort_order: 0,
                created_at: "test".into(),
                updated_at: "test".into(),
            },
            revision: ConfigRevision::from_sha256(revision.into()),
        }
    }

    fn fixture(
        app: &mut TestAppContext,
    ) -> (
        Runtime,
        Arc<Repository>,
        Entity<PreferencesPanel>,
        &mut VisualTestContext,
    ) {
        app.update(crate::init);
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let repository = Arc::new(Repository(Mutex::new(vec![
            profile("a", "a1", true),
            profile("b", "b1", false),
        ])));
        let services = PreferencesPanelServices {
            preferences: PreferencesService::new(repository.clone()),
            profiles: ProfileService::new(repository.clone(), Arc::new(DefaultShell)),
            vault_keys: None,
            configuration_changes: None,
            configuration_directory: None,
            executor: ApplicationTaskExecutor::new(runtime.handle().clone()),
        };
        let slot = Rc::new(RefCell::new(None));
        let mounted = slot.clone();
        let (_, visual) = app.add_window_view(move |window, cx| {
            let panel = cx.new(|cx| PreferencesPanel::new(services, window, cx));
            *mounted.borrow_mut() = Some(panel.clone());
            gpui_kit::base::Root::new(panel, window, cx)
        });
        let panel = slot.borrow_mut().take().unwrap();
        pump(&runtime, visual);
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.section = PreferencesSection::Profiles;
                cx.notify();
                let _ = window;
            })
        });
        pump(&runtime, visual);
        (runtime, repository, panel, visual)
    }

    fn pump(runtime: &Runtime, visual: &mut VisualTestContext) {
        for _ in 0..4 {
            visual.run_until_parked();
            runtime.block_on(tokio::task::yield_now());
            visual.update(|window, app| window.draw(app).clear(app));
        }
    }

    #[gpui_kit::test]
    fn discarded_legacy_settings_readbacks_do_not_change_the_theme_cache(app: &mut TestAppContext) {
        use dustterm_application::preferences::{TerminalColorScheme, ThemeMode};

        let (_runtime, _, panel, visual) = fixture(app);
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                let base_revision = ConfigRevision::from_sha256("legacy-base".into());
                let changed_revision = ConfigRevision::from_sha256("legacy-change".into());
                let mut original = SettingsSnapshot {
                    theme_mode: ThemeMode::Light,
                    ..SettingsSnapshot::default()
                };
                original.terminal.light_color_scheme = TerminalColorScheme::Github;
                original.terminal.dark_color_scheme = TerminalColorScheme::TokyoNight;
                original.terminal.legacy_color_scheme_missing = true;
                let mut changed = original.clone();
                changed.theme_mode = ThemeMode::Dark;
                changed.terminal.dark_color_scheme = TerminalColorScheme::Solarized;

                panel.install_settings(
                    VersionedSettings {
                        settings: original.clone(),
                        revision: Some(base_revision.clone()),
                    },
                    window,
                    cx,
                );
                let draft = panel.settings.as_mut().unwrap();
                let mut edited = draft.value().clone();
                edited.terminal.font_family = "In-flight edit".into();
                draft.replace_value(edited).unwrap();
                draft.begin_save().unwrap();

                let generation = panel.begin_settings_revision_check();
                panel.finish_settings_revision_check(
                    Ok(VersionedSettings {
                        settings: changed.clone(),
                        revision: Some(changed_revision.clone()),
                    }),
                    generation,
                    window,
                    cx,
                );
                assert_eq!(
                    panel.settings.as_ref().unwrap().status(),
                    DraftStatus::Saving
                );
                let mut original_in_dark = original.clone();
                original_in_dark.theme_mode = ThemeMode::Dark;
                PreferencesPanel::resolve_legacy_terminal_theme(&mut original_in_dark, window, cx);
                assert_eq!(
                    original_in_dark.terminal.color_scheme,
                    TerminalColorScheme::Github
                );

                panel
                    .settings
                    .as_mut()
                    .unwrap()
                    .save_outcome_unknown()
                    .unwrap();
                let generation = panel.begin_settings_revision_check();
                panel.finish_settings_revision_check(
                    Ok(VersionedSettings {
                        settings: changed.clone(),
                        revision: Some(changed_revision.clone()),
                    }),
                    generation,
                    window,
                    cx,
                );
                assert_eq!(
                    panel.settings.as_ref().unwrap().status(),
                    DraftStatus::OutcomeUnknown
                );
                let mut original_in_dark = original.clone();
                original_in_dark.theme_mode = ThemeMode::Dark;
                PreferencesPanel::resolve_legacy_terminal_theme(&mut original_in_dark, window, cx);
                assert_eq!(
                    original_in_dark.terminal.color_scheme,
                    TerminalColorScheme::Github
                );

                panel.install_settings(
                    VersionedSettings {
                        settings: original.clone(),
                        revision: Some(base_revision),
                    },
                    window,
                    cx,
                );
                panel.recovery.mode = ConfigurationMode::ReadOnlyRecovery;
                let generation = panel.begin_settings_revision_check();
                panel.finish_settings_revision_check(
                    Ok(VersionedSettings {
                        settings: changed.clone(),
                        revision: Some(changed_revision.clone()),
                    }),
                    generation,
                    window,
                    cx,
                );
                let mut original_in_dark = original;
                original_in_dark.theme_mode = ThemeMode::Dark;
                PreferencesPanel::resolve_legacy_terminal_theme(&mut original_in_dark, window, cx);
                assert_eq!(
                    original_in_dark.terminal.color_scheme,
                    TerminalColorScheme::Github
                );

                panel.recovery.mode = ConfigurationMode::ReadWrite;
                let generation = panel.begin_settings_revision_check();
                panel.finish_settings_revision_check(
                    Ok(VersionedSettings {
                        settings: changed.clone(),
                        revision: Some(changed_revision),
                    }),
                    generation,
                    window,
                    cx,
                );
                assert_eq!(
                    panel
                        .settings
                        .as_ref()
                        .unwrap()
                        .value()
                        .terminal
                        .color_scheme,
                    TerminalColorScheme::Solarized
                );
                changed.theme_mode = ThemeMode::Light;
                PreferencesPanel::resolve_legacy_terminal_theme(&mut changed, window, cx);
                assert_eq!(
                    changed.terminal.color_scheme,
                    TerminalColorScheme::Solarized
                );
            });
        });
    }

    #[gpui_kit::test]
    fn profile_watcher_preserves_edits_for_echo_and_other_profiles(app: &mut TestAppContext) {
        let (runtime, _, panel, visual) = fixture(app);
        let focus = visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                assert_eq!(panel.selected_profile_id.as_deref(), Some("a"));
                let focus = panel.profile_inputs.name.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                focus
            })
        });
        let generation = visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                let generation = panel.prepare_external_profile_change().unwrap();
                assert!(!panel.loading_profiles);
                panel
                    .profile_inputs
                    .name
                    .update(cx, |input, cx| input.replace_all("Local edit", window, cx));
                generation
            })
        });
        pump(&runtime, visual);
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.finish_profile_revision_check(
                    Ok(vec![profile("a", "a1", true), profile("b", "b2", false)]),
                    generation,
                    window,
                    cx,
                );
                let draft = panel.profile_draft.as_ref().unwrap();
                assert_eq!(draft.status(), DraftStatus::Ready);
                assert_eq!(draft.value().name, "Local edit");
                assert!(draft.is_dirty());
                assert!(panel.profile_list_error.is_none());
                assert_eq!(
                    panel.profile_rows[1].revision,
                    ConfigRevision::from_sha256("b2".into())
                );
                assert_eq!(window.focused(cx), Some(focus.clone()));
            })
        });
        let generation = visual.update(|_, app| {
            panel.update(app, |panel, _| {
                panel.prepare_external_profile_change().unwrap()
            })
        });
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.finish_profile_revision_check(
                    Ok(vec![profile("a", "a2", true), profile("b", "b2", false)]),
                    generation,
                    window,
                    cx,
                );
                let draft = panel.profile_draft.as_ref().unwrap();
                assert_eq!(draft.status(), DraftStatus::ExternalConflict);
                assert_eq!(draft.value().name, "Local edit");
                assert!(panel.profile_list_error.is_some());
                assert_eq!(window.focused(cx), Some(focus.clone()));
            })
        });
    }

    #[gpui_kit::test]
    fn profile_watcher_preserves_new_unsaved_draft(app: &mut TestAppContext) {
        let (runtime, _, panel, visual) = fixture(app);
        let (id, generation) = visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.create_profile_in_group(window, cx);
                panel
                    .profile_inputs
                    .name
                    .update(cx, |input, cx| input.replace_all("New draft", window, cx));
                let id = panel.profile_draft.as_ref().unwrap().value().id.clone();
                let generation = panel.prepare_external_profile_change().unwrap();
                assert!(!panel.loading_profiles);
                (id, generation)
            })
        });
        pump(&runtime, visual);
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.finish_profile_revision_check(
                    Ok(vec![profile("a", "a2", true)]),
                    generation,
                    window,
                    cx,
                );
                let draft = panel.profile_draft.as_ref().unwrap();
                assert_eq!(draft.value().id, id);
                assert_eq!(draft.value().name, "New draft");
                assert_eq!(draft.status(), DraftStatus::Ready);
                assert!(panel.selected_profile_id.is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn profile_watcher_rechecks_after_overlapping_explicit_reload(app: &mut TestAppContext) {
        let (runtime, repository, panel, visual) = fixture(app);
        let (watch, reload) = visual.update(|_, app| {
            panel.update(app, |panel, _| {
                let watch = panel.prepare_external_profile_change().unwrap();
                let reload = panel.begin_profile_load();
                assert!(panel.loading_profiles && panel.profiles_watch_pending);
                (watch, reload)
            })
        });
        *repository.0.lock().unwrap() = vec![profile("a", "a2", true)];
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.finish_profile_revision_check(
                    Ok(vec![profile("a", "stale", true)]),
                    watch,
                    window,
                    cx,
                );
                assert!(panel.loading_profiles);
                panel.finish_profile_load(Ok(vec![profile("a", "a1", true)]), reload, window, cx);
                assert!(!panel.loading_profiles);
                assert!(panel.profiles_watch_in_flight);
            })
        });
        pump(&runtime, visual);
        visual.update(|_, app| {
            let panel = panel.read(app);
            assert_eq!(
                panel.profile_rows[0].revision,
                ConfigRevision::from_sha256("a2".into())
            );
            assert!(!panel.profiles_watch_in_flight);
        });
    }
}
