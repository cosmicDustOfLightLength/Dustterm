
#[path = "preferences_color_sampling.rs"]
mod color_sampling;

#[path = "preferences_keyword_regressions.rs"]
mod keyword_regressions;

#[path = "preferences_initial_scroll.rs"]
mod initial_scroll;

#[path = "preferences_save_recovery.rs"]
mod save_recovery;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use gpui_kit::{
    AppContext as _, Bounds, ElementId, Entity, MouseButton, Pixels, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, hsla, point, px, size,
};
use dustterm_application::{
    AppError, AppResult, ApplicationTaskExecutor,
    preferences::{
        ConfigurationGuideStatus, ConfigurationRepository, DefaultLocalShellProvider,
        KeybindingScope, PreferencesService, ProfileDraft, ProfileRepository, ProfileRevision,
        ProfileService, SettingsRepository, SettingsSnapshot, VersionedProfile, VersionedSettings,
    },
};
use dustterm_domain::{
    preferences::{
        ConfigDocument, ConfigDocumentPath, ConfigRevision, ConfigurationMode,
        ConfigurationRecoveryState,
    },
    sessions::LocalSessionTarget,
};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot;

use super::render_desktop_about::{
    MAIN_SHORTCUT_PRESENTATIONS, display_repository_url, display_shortcut,
    main_settings_shortcut_visible, main_shortcut_order, main_shortcut_presentation,
    shortcut_display_scope,
};
use super::{KeyboardPlatform, PreferencesPanel, PreferencesPanelServices};

const GPUI_ONLY_SHORTCUT_ACTIONS: [&str; 5] = [
    "terminal.search",
    "workspace.quickOpen",
    "workspace.commandPalette",
    "application.quit",
    "terminal.paste",
];

#[derive(Clone)]
struct MemorySettingsRepository {
    state: Arc<Mutex<MemorySettingsState>>,
}

struct MemorySettingsState {
    settings: SettingsSnapshot,
    revision: Option<ConfigRevision>,
    next_revision: u64,
    save_count: usize,
    save_attempt_count: usize,
    fail_next_settings_save: bool,
    fail_settings_save_attempt: Option<usize>,
    hold_next_settings_save: Option<oneshot::Receiver<()>>,
    unknown_after_settings_save: bool,
    unknown_without_settings_save: bool,
    unknown_after_settings_save_confirmable: bool,
    fail_next_settings_read: bool,
    settings_read_count: usize,
    profiles: Vec<VersionedProfile>,
    profile_saves: usize,
    unknown_after_profile_save: bool,
    unknown_after_default_save: bool,
}

impl MemorySettingsRepository {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MemorySettingsState {
                settings: SettingsSnapshot::default(),
                revision: None,
                next_revision: 1,
                save_count: 0,
                save_attempt_count: 0,
                fail_next_settings_save: false,
                fail_settings_save_attempt: None,
                hold_next_settings_save: None,
                unknown_after_settings_save: false,
                unknown_without_settings_save: false,
                unknown_after_settings_save_confirmable: false,
                fail_next_settings_read: false,
                settings_read_count: 0,
                profiles: Vec::new(),
                profile_saves: 0,
                unknown_after_profile_save: false,
                unknown_after_default_save: false,
            })),
        }
    }

    fn snapshot(&self) -> (SettingsSnapshot, usize) {
        let state = self.state.lock().expect("settings state is not poisoned");
        (state.settings.clone(), state.save_count)
    }

    fn fail_next_settings_save(&self) {
        self.state.lock().unwrap().fail_next_settings_save = true;
    }

    fn save_attempt_count(&self) -> usize {
        self.state.lock().unwrap().save_attempt_count
    }

    fn fail_next_settings_read(&self) {
        self.state.lock().unwrap().fail_next_settings_read = true;
    }

}

#[async_trait]
impl SettingsRepository for MemorySettingsRepository {
    async fn load_settings(&self) -> AppResult<VersionedSettings> {
        let mut state = self.state.lock().expect("settings state is not poisoned");
        state.settings_read_count += 1;
        if std::mem::take(&mut state.fail_next_settings_read) {
            return Err(AppError::infrastructure("Test text"));
        }
        let settings = state.settings.clone();
        Ok(VersionedSettings {
            settings,
            revision: state.revision.clone(),
        })
    }

    async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        let hold = {
            let mut state = self.state.lock().expect("settings state is not poisoned");
            state.save_attempt_count += 1;
            let attempt = state.save_attempt_count;
            if std::mem::take(&mut state.fail_next_settings_save) {
                return Err(AppError::infrastructure("Test text 2"));
            }
            if state.fail_settings_save_attempt == Some(attempt) {
                state.fail_settings_save_attempt = None;
                return Err(AppError::infrastructure("Test text 3"));
            }
            if state.revision != expected_revision {
                return Err(AppError::conflict("revision"));
            }
            state.hold_next_settings_save.take()
        };
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        let mut state = self.state.lock().expect("settings state is not poisoned");
        if state.revision != expected_revision {
            return Err(AppError::conflict("revision"));
        }
        if std::mem::take(&mut state.unknown_without_settings_save) {
            state.fail_next_settings_read = true;
            return Err(AppError::outcome_unknown("Test text 4"));
        }
        let revision = ConfigRevision::from_sha256(format!("settings-ui-{}", state.next_revision));
        state.next_revision += 1;
        state.save_count += 1;
        state.settings = settings.clone();
        state.revision = Some(revision.clone());
        if std::mem::take(&mut state.unknown_after_settings_save) {
            state.fail_next_settings_read = true;
            return Err(AppError::outcome_unknown("Test text 4"));
        }
        if std::mem::take(&mut state.unknown_after_settings_save_confirmable) {
            return Err(AppError::outcome_unknown("Test text 4"));
        }
        Ok(VersionedSettings {
            settings,
            revision: Some(revision),
        })
    }
}

#[async_trait]
impl ConfigurationRepository for MemorySettingsRepository {
    fn recovery_state(&self) -> ConfigurationRecoveryState {
        ConfigurationRecoveryState {
            mode: ConfigurationMode::ReadWrite,
            issues: Vec::new(),
        }
    }

    async fn read(&self, _path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        Err(AppError::unsupported("UI fixture"))
    }

    async fn write(
        &self,
        _path: ConfigDocumentPath,
        _source: String,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        Err(AppError::unsupported("UI fixture 2"))
    }

    fn configuration_guide_status(&self) -> ConfigurationGuideStatus {
        ConfigurationGuideStatus::Current
    }
}

#[async_trait]
impl ProfileRepository for MemorySettingsRepository {
    async fn list_profiles(&self) -> AppResult<Vec<dustterm_domain::preferences::TerminalProfile>> {
        Ok(self
            .list_versioned_profiles()
            .await?
            .into_iter()
            .map(|row| row.profile)
            .collect())
    }

    async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
        Ok(self
            .state
            .lock()
            .expect("settings state is not poisoned")
            .profiles
            .clone())
    }

    async fn get_profile(&self, id: &str) -> AppResult<Option<VersionedProfile>> {
        Ok(self
            .state
            .lock()
            .expect("settings state is not poisoned")
            .profiles
            .iter()
            .find(|row| row.profile.id == id)
            .cloned())
    }

    async fn save_profile(
        &self,
        draft: ProfileDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        let mut state = self.state.lock().expect("settings state is not poisoned");
        let id = draft
            .id
            .clone()
            .expect("profile editor supplies a stable ID");
        let index = state.profiles.iter().position(|row| row.profile.id == id);
        if index.map(|index| state.profiles[index].revision.clone()) != expected_revision {
            return Err(AppError::conflict("Profile revision changed"));
        }
        let is_default = index.is_some_and(|index| state.profiles[index].profile.is_default);
        state.next_revision += 1;
        state.profile_saves += 1;
        let row = VersionedProfile {
            profile: dustterm_domain::preferences::TerminalProfile {
                icon: None,
                id,
                name: draft.name,
                shell: draft.shell,
                args: draft.args,
                cwd: draft.cwd,
                env: draft.env,
                is_default,
                sidebar_group_id: draft.sidebar_group_id,
                sort_order: draft.sort_order,
                created_at: "test".into(),
                updated_at: "test".into(),
            },
            revision: ConfigRevision::from_sha256(format!("profile-ui-{}", state.next_revision)),
        };
        if let Some(index) = index {
            state.profiles[index] = row.clone();
        } else {
            state.profiles.push(row.clone());
        }
        if std::mem::take(&mut state.unknown_after_profile_save) {
            return Err(AppError::outcome_unknown("Profile save outcome unknown"));
        }
        Ok(row)
    }

    async fn delete_profile(&self, id: &str, expected_revision: ConfigRevision) -> AppResult<bool> {
        let mut state = self.state.lock().expect("settings state is not poisoned");
        let Some(index) = state.profiles.iter().position(|row| row.profile.id == id) else {
            return Ok(false);
        };
        if state.profiles[index].revision != expected_revision {
            return Err(AppError::conflict("Profile revision changed"));
        }
        state.profiles.remove(index);
        Ok(true)
    }

    async fn set_default_profile(
        &self,
        id: &str,
        expected_revisions: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        let mut state = self.state.lock().expect("settings state is not poisoned");
        if expected_revisions.len() != state.profiles.len()
            || state.profiles.iter().any(|row| {
                !expected_revisions.iter().any(|revision| {
                    revision.profile_id == row.profile.id && revision.revision == row.revision
                })
            })
        {
            return Err(AppError::conflict("Profile revisions changed"));
        }
        if !state.profiles.iter().any(|row| row.profile.id == id) {
            return Err(AppError::not_found("Profile missing"));
        }
        for row in &mut state.profiles {
            row.profile.is_default = row.profile.id == id;
        }
        let row = state
            .profiles
            .iter()
            .find(|row| row.profile.id == id)
            .expect("validated profile")
            .clone();
        if std::mem::take(&mut state.unknown_after_default_save) {
            return Err(AppError::outcome_unknown("Default profile outcome unknown"));
        }
        Ok(row)
    }
}

struct TestDefaultShell;

impl DefaultLocalShellProvider for TestDefaultShell {
    fn resolve_default(&self) -> AppResult<LocalSessionTarget> {
        Ok(LocalSessionTarget {
            program: OsString::from("dustterm-settings-test-shell"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        })
    }
}

fn fixture(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Entity<PreferencesPanel>,
    MemorySettingsRepository,
    &mut VisualTestContext,
) {
    app.update(crate::init);
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("settings UI test runtime");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let repository = MemorySettingsRepository::new();
    let preferences = PreferencesService::new(Arc::new(repository.clone()));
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
        let panel = cx.new(|cx| {
            PreferencesPanel::new(services, window, cx)
        });
        *mounted_panel.borrow_mut() = Some(panel.clone());
        gpui_kit::base::Root::new(panel, window, cx)
    });
    let panel = mounted
        .borrow_mut()
        .take()
        .expect("production PreferencesPanel mounted");
    pump_runtime(&runtime, visual);
    (runtime, panel, repository, visual)
}

fn pump_runtime(runtime: &Runtime, visual: &mut VisualTestContext) {
    for _ in 0..4 {
        visual
            .cx
            .background_executor
            .advance_clock(Duration::from_millis(400));
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
        draw(visual);
    }
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
}

fn observed_element(
    visual: &mut VisualTestContext,
    selector: &str,
) -> gpui_kit::base::test_support::ElementSnapshot {
    draw(visual);
    let id: ElementId = selector.to_owned().into();
    visual.update(|window, _| {
        gpui_kit::base::test_support::find(window, &[], &id)
            .or_else(|| {
                gpui_kit::base::test_support::snapshots(window)
                    .into_iter()
                    .filter(|snapshot| snapshot.path().contains(&id))
                    .min_by_key(|snapshot| (snapshot.value().is_none(), snapshot.path().len()))
            })
            .unwrap_or_else(|| {
                let paths = gpui_kit::base::test_support::snapshots(window)
                    .iter()
                    .map(|snapshot| format!("{:?}", snapshot.path()))
                    .collect::<Vec<_>>()
                    .join(", ");
                panic!("production control {selector} has no observation snapshot; paths: {paths}")
            })
    })
}

fn target_geometry(visual: &mut VisualTestContext, selector: &str) -> (Bounds<Pixels>, bool) {
    draw(visual);
    let id: ElementId = selector.to_owned().into();
    visual.update(|window, _| {
        let snapshot = gpui_kit::base::test_support::find(window, &[], &id).or_else(|| {
            gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .filter(|snapshot| snapshot.path().contains(&id))
                .min_by_key(|snapshot| snapshot.path().len())
        });
        if let Some(snapshot) = snapshot {
            let mut visible = snapshot.visible();
            for (container, selector) in [
                ("keyword-rule-list-scroll", "keyword-rule-list-viewport"),
                (
                    "keyword-rule-editor-content",
                    "keyword-rule-editor-viewport",
                ),
            ] {
                if snapshot.path().contains(&ElementId::from(container))
                    && let Some(clip) = window.debug_selector_bounds(selector)
                {
                    let clip = clip.intersect(&window.visual_viewport_bounds());
                    visible &= bounds_within_viewport(snapshot.bounds(), clip);
                }
            }
            return (snapshot.bounds(), visible);
        }

        let bounds = window.debug_selector_bounds(selector).unwrap_or_else(|| {
            panic!("production control {selector} has no snapshot or debug bounds")
        });
        let viewport = window.visual_viewport_bounds();
        (bounds, bounds_within_viewport(bounds, viewport))
    })
}

fn bounds_within_viewport(bounds: Bounds<Pixels>, viewport: Bounds<Pixels>) -> bool {
    const EDGE_EPSILON: f64 = 0.75;
    bounds.left().to_f64() + EDGE_EPSILON >= viewport.left().to_f64()
        && bounds.top().to_f64() + EDGE_EPSILON >= viewport.top().to_f64()
        && bounds.right().to_f64() <= viewport.right().to_f64() + EDGE_EPSILON
        && bounds.bottom().to_f64() <= viewport.bottom().to_f64() + EDGE_EPSILON
}

fn click(visual: &mut VisualTestContext, selector: &str) {
    let (bounds, visible) = target_geometry(visual, selector);
    assert!(visible, "production control {selector} is visible");
    let position = bounds.center();
    visual.simulate_mouse_move(position, None, Default::default());
    visual.simulate_mouse_down(position, MouseButton::Left, Default::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
    draw(visual);
}

fn scroll_until_visible(
    visual: &mut VisualTestContext,
    selector: &str,
    anchor: &str,
    delta_y: f32,
) {
    for _ in 0..32 {
        if target_geometry(visual, selector).1 {
            return;
        }
        let bounds = target_geometry(visual, anchor).0;
        let viewport = visual.update(|window, _| window.visual_viewport_bounds());
        let clipped = bounds.intersect(&viewport);
        let position = if clipped.size.width > px(0.) && clipped.size.height > px(0.) {
            clipped.center()
        } else {
            viewport.center()
        };
        visual.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0., delta_y)),
            ..Default::default()
        });
        draw(visual);
    }
    assert_rendered(visual, selector);
}

fn scroll_target_fully_into_content_clip(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    selector: &str,
) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let mut previous = None;
    for _ in 0..48 {
        let (bounds, visible) = target_geometry(visual, selector);
        let clip = visual.update(|_, cx| panel.read(cx).content_scroll.bounds());
        assert!(
            clip.size.width.to_f64() > 0. && clip.size.height.to_f64() > 0.,
            "preferences content clip must be laid out before scrolling {selector}: {clip:?}"
        );
        if bounds_within_viewport(bounds, clip) {
            if visible && previous == Some((bounds, clip)) {
                return (bounds, clip);
            }
            previous = visible.then_some((bounds, clip));
            continue;
        }

        previous = None;
        let direction = if bounds.top() < clip.top() { 1. } else { -1. };
        visual.simulate_event(ScrollEvent {
            position: clip.center(),
            delta: ScrollDelta::Lines(point(0., direction)),
            ..Default::default()
        });
        draw(visual);
    }

    let bounds = target_geometry(visual, selector).0;
    let clip = visual.update(|_, cx| panel.read(cx).content_scroll.bounds());
    panic!("{selector} did not fully enter content clip: bounds={bounds:?}, clip={clip:?}");
}

fn replace_keyword_field(
    visual: &mut VisualTestContext,
    selector: &str,
    anchor: &str,
    delta_y: f32,
    value: &str,
) {
    scroll_until_visible(visual, selector, anchor, delta_y);
    click(visual, selector);
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input(value);
    draw(visual);
}

fn create_keyword_rule(
    runtime: &Runtime,
    visual: &mut VisualTestContext,
    pattern: &str,
    note: &str,
    previous_anchor: Option<&str>,
) {
    if let Some(anchor) = previous_anchor {
        scroll_until_visible(visual, "keyword-new", anchor, 8.);
    }
    click(visual, "keyword-new");
    replace_keyword_field(visual, "keyword-pattern-field", "keyword-new", -8., pattern);
    replace_keyword_field(
        visual,
        "keyword-note-field",
        "keyword-pattern-field",
        -8.,
        note,
    );
    scroll_until_visible(visual, "keyword-save", "keyword-note-field", -8.);
    click(visual, "keyword-save");
    pump_runtime(runtime, visual);
}

fn assert_rendered(visual: &mut VisualTestContext, selector: &str) {
    let (_, visible) = target_geometry(visual, selector);
    assert!(
        visible,
        "expected production control {selector} to be visible"
    );
}

fn assert_not_rendered(visual: &mut VisualTestContext, selector: &str) {
    draw(visual);
    let id: ElementId = selector.to_owned().into();
    assert!(
        visual.update(|window, _| {
            !gpui_kit::base::test_support::snapshots(window)
                .iter()
                .any(|snapshot| snapshot.path().contains(&id))
        }),
        "expected production control {selector} to be absent"
    );
}

#[gpui_kit::test]
fn production_navigation_opens_all_settings_pages(app: &mut TestAppContext) {
    let (_runtime, _panel, _repository, visual) = fixture(app);
    for (navigation, control) in [
        (
            "preferences-nav-appearance",
            "settings-interface-language-select",
        ),
        ("preferences-nav-terminal", "terminal-scheme-dustterm"),
        ("preferences-nav-profiles", "profile-create"),
        ("preferences-nav-keywords", "keyword-new"),
        ("preferences-nav-suggestions", "suggestions-enabled"),
        ("preferences-nav-sftp", "preferences-sftp-advanced"),
        ("preferences-nav-data", "data-folder-toggle-key"),
        ("preferences-nav-desktop", "desktop-notifications-enabled"),
        (
            "preferences-nav-shortcuts",
            "settings-shortcut-platform-windows",
        ),
        ("preferences-nav-about", "settings-about-github"),
        ("preferences-nav-about", "data-folder-open-directory"),
    ] {
        scroll_until_visible(visual, navigation, "preferences-navigation-viewport", -8.);
        click(visual, navigation);
        assert_rendered(visual, control);
    }
}

#[gpui_kit::test]
fn profile_page_creates_edits_and_selects_the_shared_default(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Test PowerShell");
    click(visual, "profile-shell-field");
    visual.simulate_input("pwsh.exe");
    scroll_until_visible(
        visual,
        "profile-save",
        "preferences-profile-form-scroll",
        -8.,
    );
    click(visual, "profile-save");
    pump_runtime(&runtime, visual);
    let id = {
        let state = repository.state.lock().expect("test repository");
        assert_eq!(state.profiles.len(), 1);
        assert_eq!(state.profiles[0].profile.shell, "pwsh.exe");
        state.profiles[0].profile.id.clone()
    };
    scroll_until_visible(
        visual,
        "profile-set-default",
        "preferences-profile-form-scroll",
        -8.,
    );
    click(visual, "profile-set-default");
    pump_runtime(&runtime, visual);
    assert!(
        repository.state.lock().expect("test repository").profiles[0]
            .profile
            .is_default
    );

    scroll_until_visible(
        visual,
        "profile-name-field",
        "preferences-profile-form-scroll",
        8.,
    );
    click(visual, "profile-name-field");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("Updated PowerShell");
    scroll_until_visible(
        visual,
        "profile-save",
        "preferences-profile-form-scroll",
        -8.,
    );
    click(visual, "profile-save");
    pump_runtime(&runtime, visual);
    let profiles = ProfileService::new(Arc::new(repository.clone()), Arc::new(TestDefaultShell));
    let current = runtime
        .block_on(profiles.get_profile(&id))
        .expect("read Profile")
        .expect("saved Profile");
    assert_eq!(current.profile.name, "Updated PowerShell");
    assert!(current.profile.is_default);
    let target = runtime
        .block_on(profiles.default_local_session_target())
        .expect("resolve default");
    assert_eq!(target.program, OsString::from("pwsh.exe"));
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).selected_profile_id.clone()),
        Some(id)
    );
}

fn deliver_profile_confirmation_frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(window.simulate_next_frame(cx) > 0);
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
}

fn assert_profile_confirmation_tab_cycle(
    visual: &mut VisualTestContext,
    cancel: &gpui_kit::FocusHandle,
    confirm: &gpui_kit::FocusHandle,
) {
    assert!(visual.update(|window, _| cancel.is_focused(window)));
    for (key, expected) in [
        ("tab", confirm),
        ("tab", cancel),
        ("shift-tab", confirm),
        ("shift-tab", cancel),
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
fn profile_switch_confirmation_traps_focus_and_preserves_draft(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Unfinished profile");
    draw(visual);
    click(visual, "profile-create");
    assert!(visual.update(|_, cx| panel.read(cx).profile_switch_confirmation));
    let previous = visual.update(|window, cx| window.focused(cx));
    deliver_profile_confirmation_frame(visual);
    let (cancel, confirm) = visual.update(|_, cx| {
        let focus = &panel.read(cx).profile_switch_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    assert_profile_confirmation_tab_cycle(visual, &cancel, &confirm);
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).profile_switch_confirmation));
    assert_eq!(visual.update(|window, cx| window.focused(cx)), previous);
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .profile_draft
            .as_ref()
            .unwrap()
            .value()
            .name
            .clone()),
        "Unfinished profile"
    );
}

#[gpui_kit::test]
fn profile_switch_preserves_draft_when_target_disappears(app: &mut TestAppContext) {
    let (runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Target profile");
    click(visual, "profile-shell-field");
    visual.simulate_input("pwsh.exe");
    scroll_until_visible(
        visual,
        "profile-save",
        "preferences-profile-form-scroll",
        -8.,
    );
    click(visual, "profile-save");
    pump_runtime(&runtime, visual);
    let target_id = visual.update(|_, cx| panel.read(cx).selected_profile_id.clone().unwrap());

    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Preserved draft");
    click(visual, &format!("profile-select-{target_id}"));
    deliver_profile_confirmation_frame(visual);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.profile_rows.retain(|row| row.profile.id != target_id);
            cx.notify();
        })
    });
    click(visual, "profile-switch-discard");
    assert!(!visual.update(|_, cx| panel.read(cx).profile_switch_confirmation));
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .profile_draft
            .as_ref()
            .unwrap()
            .value()
            .name
            .clone()),
        "Preserved draft"
    );
    assert!(visual.update(|_, cx| panel.read(cx).profile_draft.as_ref().unwrap().is_dirty()));
}

#[gpui_kit::test]
fn quitting_over_profile_confirmation_restores_the_original_confirmation(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Unfinished profile");
    draw(visual);
    click(visual, "profile-create");
    deliver_profile_confirmation_frame(visual);

    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_close(cx)));
    assert!(!visual.update(|_, cx| panel.read(cx).close_confirmation));
    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    deliver_profile_confirmation_frame(visual);
    assert_not_rendered(visual, "profile-switch-cancel");
    let (cancel, confirm) = visual.update(|_, cx| {
        let focus = &panel.read(cx).quit_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    assert_profile_confirmation_tab_cycle(visual, &cancel, &confirm);

    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(!visual.update(|_, cx| panel.read(cx).quit_confirmation));
    assert!(visual.update(|_, cx| panel.read(cx).profile_switch_confirmation));
    assert_rendered(visual, "profile-switch-cancel");
    let original_cancel = visual.update(|_, cx| {
        panel
            .read(cx)
            .profile_switch_confirmation_focus
            .keep_editing
            .clone()
    });
    assert!(visual.update(|window, _| original_cancel.is_focused(window)));
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .profile_draft
            .as_ref()
            .unwrap()
            .value()
            .name
            .clone()),
        "Unfinished profile"
    );

    assert!(!visual.update(|_, cx| panel.update(cx, |panel, cx| panel.request_quit(cx))));
    deliver_profile_confirmation_frame(visual);
    click(visual, "preferences-quit-confirm");
    assert!(!visual.update(|_, cx| panel.read(cx).profile_switch_confirmation));
    assert!(visual.update(|_, cx| panel.read(cx).pending_profile_selection.is_none()));
    assert_not_rendered(visual, "profile-switch-cancel");
}

#[gpui_kit::test]
fn profile_reload_confirmation_preserves_draft_and_can_reopen(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Reload draft");
    draw(visual);
    for _ in 0..2 {
        click(visual, "profile-reload");
        assert!(visual.update(|_, cx| panel.read(cx).profile_reload_confirmation));
        deliver_profile_confirmation_frame(visual);
        let (cancel, confirm) = visual.update(|_, cx| {
            let focus = &panel.read(cx).profile_reload_confirmation_focus;
            (focus.keep_editing.clone(), focus.discard.clone())
        });
        assert_profile_confirmation_tab_cycle(visual, &cancel, &confirm);
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(!visual.update(|_, cx| panel.read(cx).profile_reload_confirmation));
        assert_eq!(
            visual.update(|_, cx| panel
                .read(cx)
                .profile_draft
                .as_ref()
                .unwrap()
                .value()
                .name
                .clone()),
            "Reload draft"
        );
    }
}

#[gpui_kit::test]
fn profile_delete_confirmation_traps_focus_and_requires_explicit_confirmation(
    app: &mut TestAppContext,
) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Profile to delete");
    click(visual, "profile-shell-field");
    visual.simulate_input("pwsh.exe");
    scroll_until_visible(
        visual,
        "profile-save",
        "preferences-profile-form-scroll",
        -8.,
    );
    click(visual, "profile-save");
    pump_runtime(&runtime, visual);
    assert_eq!(repository.state.lock().unwrap().profiles.len(), 1);

    click(visual, "profile-delete");
    deliver_profile_confirmation_frame(visual);
    let (cancel, confirm) = visual.update(|_, cx| {
        let focus = &panel.read(cx).profile_delete_confirmation_focus;
        (focus.keep_editing.clone(), focus.discard.clone())
    });
    assert_profile_confirmation_tab_cycle(visual, &cancel, &confirm);
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert_eq!(repository.state.lock().unwrap().profiles.len(), 1);

    let original_id = visual.update(|_, cx| panel.read(cx).selected_profile_id.clone());
    click(visual, "profile-delete");
    deliver_profile_confirmation_frame(visual);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.selected_profile_id = Some("changed-profile".to_owned());
            cx.notify();
        });
    });
    click(visual, "profile-delete-confirm");
    assert!(!visual.update(|_, cx| panel.read(cx).profile_operation_running));
    assert_eq!(repository.state.lock().unwrap().profiles.len(), 1);
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).status.clone()),
        Some(
            crate::locale::text("The profile changed. Review it before deleting again.",)
                .to_string()
        )
    );
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.selected_profile_id = original_id;
            cx.notify();
        });
    });

    click(visual, "profile-delete");
    deliver_profile_confirmation_frame(visual);
    click(visual, "profile-delete-confirm");
    pump_runtime(&runtime, visual);
    assert!(repository.state.lock().unwrap().profiles.is_empty());
    assert!(!visual.update(|_, cx| panel.read(cx).profile_delete_confirmation));
}

#[gpui_kit::test]
fn profile_unknown_save_requires_matching_readback(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-profiles");
    click(visual, "profile-create");
    click(visual, "profile-name-field");
    visual.simulate_input("Unknown result");
    click(visual, "profile-shell-field");
    visual.simulate_input("cmd.exe");
    repository
        .state
        .lock()
        .expect("test repository")
        .unknown_after_profile_save = true;
    scroll_until_visible(
        visual,
        "profile-save",
        "preferences-profile-form-scroll",
        -8.,
    );
    click(visual, "profile-save");
    pump_runtime(&runtime, visual);
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .profile_draft
            .as_ref()
            .map(|draft| draft.status())),
        Some(super::DraftStatus::OutcomeUnknown)
    );
    click(visual, "profile-reload");
    pump_runtime(&runtime, visual);
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .profile_draft
            .as_ref()
            .map(|draft| draft.status())),
        Some(super::DraftStatus::Ready)
    );
    assert_eq!(
        repository
            .state
            .lock()
            .expect("test repository")
            .profile_saves,
        1
    );
}

#[gpui_kit::test]
fn search_changes_page_only_after_a_real_result_click(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    assert_rendered(visual, "settings-interface-language-select");

    click(visual, "preferences-search");
    visual.simulate_input("SFTP");
    draw(visual);
    assert_rendered(visual, "settings-interface-language-select");
    assert_rendered(visual, "preferences-search-clear");

    click(visual, "preferences-search-clear");
    assert!(visual.update(|_, cx| { panel.read(cx).navigation_search_query.is_empty() }));
    click(visual, "preferences-search");
    visual.simulate_input("SFTP");
    draw(visual);
    assert_rendered(visual, "preferences-nav-settings-sftp-panel");

    click(visual, "preferences-nav-settings-sftp-panel");
    assert_rendered(visual, "preferences-sftp-advanced");
    assert_rendered(visual, "preferences-nav-appearance");
    assert!(visual.update(|_, cx| { panel.read(cx).navigation_search_query.is_empty() }));
}

#[gpui_kit::test]
fn terminal_theme_selector_works_without_renderer_disclosure(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);

    for window_size in [size(px(1440.), px(900.)), size(px(800.), px(600.))] {
        visual.simulate_resize(window_size);
        draw(visual);
        click(visual, "preferences-nav-appearance");
        click(visual, "preferences-nav-terminal");
        visual.update(|_, cx| panel.read(cx).content_scroll.scroll_to_top_of_item(0));
        draw(visual);

        assert_not_rendered(visual, "terminal-renderer-disclosure");
        scroll_target_fully_into_content_clip(visual, &panel, "terminal-scheme-github");
        click(visual, "terminal-scheme-github");
        pump_runtime(&runtime, visual);
        assert_eq!(
            repository.snapshot().0.terminal.color_scheme,
            dustterm_application::preferences::TerminalColorScheme::Github
        );
    }
}

struct TerminalPreviewObserver {
    _subscription: gpui_kit::Subscription,
}

#[gpui_kit::test]
fn terminal_selection_copy_switch_row_and_keyboard_activate_once(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    visual.simulate_resize(size(px(1440.), px(900.)));
    draw(visual);
    click(visual, "preferences-nav-terminal");
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-selection-copy");

    let previews = std::rc::Rc::new(std::cell::Cell::new(0));
    let _observer = visual.update(|_, cx| {
        let previews = previews.clone();
        cx.new(|cx| {
            let subscription = cx.subscribe(
                &panel,
                move |_: &mut TerminalPreviewObserver, _, event: &super::PreferencesEvent, _| {
                    if matches!(event, super::PreferencesEvent::SettingsPreview(_)) {
                        previews.set(previews.get() + 1);
                    }
                },
            );
            TerminalPreviewObserver {
                _subscription: subscription,
            }
        })
    });

    let original = repository.snapshot().0.terminal.selection_copy;
    click(visual, "terminal-selection-copy");
    assert_eq!(previews.get(), 1, "switch click emits exactly one preview");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .settings_snapshot()
            .unwrap()
            .terminal
            .selection_copy),
        !original
    );
    assert_eq!(
        observed_element(visual, "terminal-selection-copy").focused(),
        Some(true)
    );
    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.terminal.selection_copy, !original);

    let keystroke = gpui_kit::Keystroke::parse("space").unwrap();
    visual.simulate_event(gpui_kit::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(gpui_kit::KeyUpEvent { keystroke });
    draw(visual);
    assert_eq!(previews.get(), 2, "keyboard emits exactly one preview");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .settings_snapshot()
            .unwrap()
            .terminal
            .selection_copy),
        original
    );
    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.terminal.selection_copy, original);

    let row = visual.update(|window, _| {
        window
            .debug_selector_bounds("terminal-selection-copy-row")
            .expect("selection copy row exposes its actual bounds")
    });
    let switch = target_geometry(visual, "terminal-selection-copy").0;
    let position = point(row.left() + px(8.), row.center().y);
    assert!(row.contains(&position) && !switch.contains(&position));
    visual.simulate_mouse_move(position, None, Default::default());
    draw(visual);
    visual.simulate_mouse_down(position, MouseButton::Left, Default::default());
    draw(visual);
    visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
    draw(visual);
    assert_eq!(previews.get(), 3, "row click emits exactly one preview");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .settings_snapshot()
            .unwrap()
            .terminal
            .selection_copy),
        !original
    );
    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.terminal.selection_copy, !original);
}

#[gpui_kit::test]
fn terminal_cursor_choices_and_blink_share_persisted_draft(app: &mut TestAppContext) {
    use dustterm_application::preferences::TerminalCursorStyle;

    let (runtime, panel, repository, visual) = fixture(app);
    visual.simulate_resize(size(px(1440.), px(900.)));
    draw(visual);
    click(visual, "preferences-nav-terminal");
    let original_blink = repository.snapshot().0.terminal.cursor_blink;
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-cursor-blink");
    click(visual, "terminal-cursor-blink");

    for (selector, style) in [
        ("terminal-cursor-block", TerminalCursorStyle::Block),
        ("terminal-cursor-bar", TerminalCursorStyle::Bar),
        ("terminal-cursor-underline", TerminalCursorStyle::Underline),
    ] {
        visual.update(|_, cx| panel.read(cx).content_scroll.scroll_to_top_of_item(0));
        draw(visual);
        scroll_target_fully_into_content_clip(visual, &panel, selector);
        click(visual, selector);
        let draft = visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().terminal);
        assert_eq!(draft.cursor_style, style);
        assert_eq!(draft.cursor_blink, !original_blink);
        pump_runtime(&runtime, visual);
        let saved = repository.snapshot().0.terminal;
        assert_eq!(saved.cursor_style, style);
        assert_eq!(saved.cursor_blink, !original_blink);
    }
}

#[gpui_kit::test]
fn terminal_switch_preserves_draft_during_read_only_recovery(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    visual.simulate_resize(size(px(1440.), px(900.)));
    draw(visual);
    click(visual, "preferences-nav-terminal");
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-selection-copy");
    let original = repository.snapshot().0.terminal.selection_copy;
    click(visual, "terminal-selection-copy");

    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.recovery.mode = ConfigurationMode::ReadOnlyRecovery;
            cx.notify();
        });
    });
    visual.update(|_, cx| panel.read(cx).content_scroll.scroll_to_top_of_item(0));
    draw(visual);
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-selection-copy");
    click(visual, "terminal-selection-copy");
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .settings_snapshot()
            .unwrap()
            .terminal
            .selection_copy),
        !original
    );
    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.terminal.selection_copy, original);

    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.recovery.mode = ConfigurationMode::ReadWrite;
            cx.notify();
        });
    });
    visual.update(|_, cx| panel.read(cx).content_scroll.scroll_to_top_of_item(0));
    draw(visual);
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-selection-copy");
    click(visual, "terminal-selection-copy");
    click(visual, "terminal-selection-copy");
    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.terminal.selection_copy, !original);
}

fn click_terminal_number_input(
    visual: &mut VisualTestContext,
    panel: &Entity<PreferencesPanel>,
    selector: &str,
) -> Bounds<Pixels> {
    visual.update(|_, cx| panel.read(cx).content_scroll.scroll_to_top_of_item(0));
    draw(visual);
    scroll_target_fully_into_content_clip(visual, panel, selector);
    let selector_id = ElementId::from(selector.to_owned());
    let bounds = visual.update(|window, _| {
        let inputs = gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter(|snapshot| {
                snapshot.path().contains(&selector_id)
                    && matches!(
                        snapshot.path().last(),
                        Some(ElementId::Name(name) | ElementId::NamedInteger(name, _))
                            if name.as_ref() == "input"
                    )
            })
            .collect::<Vec<_>>();
        assert_eq!(inputs.len(), 1, "{selector} must own one text input");
        assert!(inputs[0].visible());
        inputs[0].bounds()
    });
    let position = bounds.center();
    visual.simulate_mouse_move(position, None, Default::default());
    draw(visual);
    visual.simulate_mouse_down(position, MouseButton::Left, Default::default());
    draw(visual);
    visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
    draw(visual);
    bounds
}

#[gpui_kit::test]
fn terminal_invalid_numbers_remain_visible_and_recover(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    visual.simulate_resize(size(px(1440.), px(900.)));
    draw(visual);
    click(visual, "preferences-nav-terminal");
    let (original, initial_saves) = repository.snapshot();
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-selection-copy");
    click(visual, "terminal-selection-copy");

    let font_bounds = click_terminal_number_input(visual, &panel, "terminal-font-size");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("abc");
    draw(visual);
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_input_errors
            .contains_key("font_size")
    }));
    let error_bounds = visual.update(|window, _| {
        window
            .debug_selector_bounds("terminal-font_size-error")
            .expect("font-size error is rendered beside its input")
    });
    assert!(error_bounds.top() >= font_bounds.bottom());
    assert!(visual.update(|window, _| {
        window
            .debug_selector_bounds("terminal-save-status")
            .is_some()
    }));
    pump_runtime(&runtime, visual);
    let (saved, saves) = repository.snapshot();
    assert_eq!(saves, initial_saves);
    assert_eq!(
        saved.terminal.selection_copy,
        original.terminal.selection_copy
    );
    assert_eq!(saved.terminal.font_size, original.terminal.font_size);
    assert_eq!(
        visual.update(|_, cx| panel
            .read(cx)
            .settings_snapshot()
            .unwrap()
            .terminal
            .selection_copy),
        !original.terminal.selection_copy
    );

    visual.simulate_input("18");
    draw(visual);
    assert!(!visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_input_errors
            .contains_key("font_size")
    }));
    assert!(visual.update(|window, _| {
        window
            .debug_selector_bounds("terminal-font_size-error")
            .is_none()
    }));
    pump_runtime(&runtime, visual);
    let (saved, saves) = repository.snapshot();
    assert_eq!(saves, initial_saves + 1);
    assert_eq!(saved.terminal.font_size, 18);
    assert_eq!(
        saved.terminal.selection_copy,
        !original.terminal.selection_copy
    );

    let line_bounds = click_terminal_number_input(visual, &panel, "terminal-line-height");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("2.0");
    draw(visual);
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_issues
            .iter()
            .any(|issue| issue.kind == super::SettingsIssueKind::InvalidLineHeight)
    }));
    let error_bounds = visual.update(|window, _| {
        window
            .debug_selector_bounds("terminal-line_height-error")
            .expect("line-height error is rendered beside its input")
    });
    assert!(error_bounds.top() >= line_bounds.bottom());
    pump_runtime(&runtime, visual);
    let (still_saved, still_saves) = repository.snapshot();
    assert_eq!(still_saves, saves);
    assert_eq!(still_saved.terminal.line_height, saved.terminal.line_height);

    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("1.5");
    draw(visual);
    assert!(visual.update(|window, _| {
        window
            .debug_selector_bounds("terminal-line_height-error")
            .is_none()
    }));
    pump_runtime(&runtime, visual);
    let (saved, final_saves) = repository.snapshot();
    assert_eq!(final_saves, saves + 1);
    assert_eq!(saved.terminal.line_height, 1.5);
}

#[gpui_kit::test]
fn terminal_failed_save_retains_draft_and_retry_persists(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    visual.simulate_resize(size(px(1440.), px(900.)));
    draw(visual);
    click(visual, "preferences-nav-terminal");
    scroll_target_fully_into_content_clip(visual, &panel, "terminal-selection-copy");
    let (original, initial_saves) = repository.snapshot();
    let initial_attempts = repository.save_attempt_count();
    repository.fail_next_settings_save();
    click(visual, "terminal-selection-copy");
    pump_runtime(&runtime, visual);

    assert_eq!(repository.save_attempt_count(), initial_attempts + 1);
    assert_eq!(repository.snapshot().1, initial_saves);
    assert_eq!(
        repository.snapshot().0.terminal.selection_copy,
        original.terminal.selection_copy
    );
    assert!(visual.update(|_, cx| {
        let panel = panel.read(cx);
        let draft = panel.settings.as_ref().expect("settings loaded");
        draft.status() == super::DraftStatus::Failed
            && draft.is_dirty()
            && draft.value().terminal.selection_copy != original.terminal.selection_copy
    }));
    assert_rendered(visual, "terminal-retry-save");

    click(visual, "terminal-retry-save");
    pump_runtime(&runtime, visual);
    assert_eq!(repository.save_attempt_count(), initial_attempts + 2);
    let (saved, final_saves) = repository.snapshot();
    assert_eq!(final_saves, initial_saves + 1);
    assert_eq!(
        saved.terminal.selection_copy,
        !original.terminal.selection_copy
    );
    assert!(visual.update(|_, cx| {
        let panel = panel.read(cx);
        let draft = panel.settings.as_ref().expect("settings loaded");
        draft.status() == super::DraftStatus::Ready && !draft.is_dirty()
    }));
    assert_not_rendered(visual, "terminal-retry-save");
}

#[gpui_kit::test]
fn appearance_density_options_stack_full_width_in_main_order(app: &mut TestAppContext) {
    let (_runtime, _panel, _repository, visual) = fixture(app);
    let wide_bounds = ["density-compact", "density-comfortable", "density-spacious"]
        .map(|selector| observed_element(visual, selector).bounds());
    assert!((wide_bounds[0].origin.y - wide_bounds[1].origin.y).abs() <= px(1.0));
    assert!((wide_bounds[1].origin.y - wide_bounds[2].origin.y).abs() <= px(1.0));
    assert!((wide_bounds[0].size.width - wide_bounds[1].size.width).abs() <= px(1.5));
    assert!((wide_bounds[1].size.width - wide_bounds[2].size.width).abs() <= px(1.5));
    assert!(wide_bounds[0].right() <= wide_bounds[1].left());
    assert!(wide_bounds[1].right() <= wide_bounds[2].left());

    visual.simulate_resize(size(px(640.), px(600.)));
    draw(visual);
    let narrow_bounds = ["density-compact", "density-comfortable", "density-spacious"]
        .map(|selector| observed_element(visual, selector).bounds());
    assert!((narrow_bounds[0].origin.x - narrow_bounds[1].origin.x).abs() <= px(1.0));
    assert!((narrow_bounds[1].origin.x - narrow_bounds[2].origin.x).abs() <= px(1.0));
    assert!((narrow_bounds[0].size.width - narrow_bounds[1].size.width).abs() <= px(1.5));
    assert!((narrow_bounds[1].size.width - narrow_bounds[2].size.width).abs() <= px(1.5));
    assert!(narrow_bounds[0].bottom() <= narrow_bounds[1].top());
    assert!(narrow_bounds[1].bottom() <= narrow_bounds[2].top());
}

#[gpui_kit::test]
fn appearance_theme_click_is_applied_and_persisted(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "theme-light");

    let in_memory = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .theme_mode
    });
    assert_eq!(in_memory, super::ThemeMode::Light);

    pump_runtime(&runtime, visual);
    let (persisted, saves) = repository.snapshot();
    assert!(saves >= 1, "the production save use case must be called");
    assert_eq!(persisted.theme_mode, super::ThemeMode::Light);
}

#[gpui_kit::test]
fn app_color_scheme_selection_autosaves_without_changing_terminal(app: &mut TestAppContext) {
    use dustterm_application::preferences::AppColorScheme;

    let (runtime, panel, repository, visual) = fixture(app);
    let terminal_before = repository.snapshot().0.terminal;
    for selector in ["app-color-fleet", "app-color-claude", "app-color-vscode"] {
        scroll_target_fully_into_content_clip(visual, &panel, selector);
        click(visual, selector);
    }

    assert_eq!(
        visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().app_color_scheme),
        AppColorScheme::VsCode
    );
    pump_runtime(&runtime, visual);
    let (saved, saves) = repository.snapshot();
    assert!(saves >= 1);
    assert_eq!(saved.app_color_scheme, AppColorScheme::VsCode);
    assert_eq!(saved.terminal, terminal_before);
}

#[gpui_kit::test]
fn app_color_scheme_keyboard_navigation_changes_selection(app: &mut TestAppContext) {
    use dustterm_application::preferences::AppColorScheme;

    let (_runtime, panel, _repository, visual) = fixture(app);
    let press = |visual: &mut VisualTestContext, key: &'static str| {
        let keystroke = gpui_kit::Keystroke::parse(key).unwrap();
        visual.simulate_event(gpui_kit::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        visual.simulate_event(gpui_kit::KeyUpEvent { keystroke });
        draw(visual);
    };
    let radio_focused = |visual: &mut VisualTestContext, name: &str| {
        draw(visual);
        visual.update(|window, _| {
            gpui_kit::base::test_support::snapshots(window)
                .iter()
                .any(|snapshot| {
                    snapshot.role() == Some(gpui_kit::Role::RadioButton)
                        && snapshot.label().is_some_and(|label| label.ends_with(name))
                        && snapshot.focused() == Some(true)
                })
        })
    };

    click(visual, "preferences-search");
    // The group is one Tab stop, on its selected choice; the arrows move inside it.
    let mut reached_group = false;
    for _ in 0..128 {
        if radio_focused(visual, "Dustterm") {
            reached_group = true;
            break;
        }
        press(visual, "tab");
    }
    assert!(reached_group, "Tab must reach the selected radio");
    press(visual, "right");
    draw(visual);
    assert!(radio_focused(visual, "JetBrains"));
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().app_color_scheme),
        AppColorScheme::JetBrains
    );

    press(visual, "right");
    draw(visual);
    assert!(radio_focused(visual, "Fleet"));
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().app_color_scheme),
        AppColorScheme::Fleet
    );

    press(visual, "right");
    press(visual, "right");
    draw(visual);
    assert!(radio_focused(visual, "Claude"));
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().app_color_scheme),
        AppColorScheme::Claude
    );

    press(visual, "right");
    draw(visual);
    assert!(radio_focused(visual, "VS Code"));
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().app_color_scheme),
        AppColorScheme::VsCode
    );

    press(visual, "right");
    draw(visual);
    assert!(radio_focused(visual, &crate::locale::text("Custom")));
    visual.update(|_, cx| {
        use dustterm_application::preferences::settings::AppColorRole;
        let settings = panel.read(cx).settings_snapshot().unwrap();
        assert_eq!(settings.app_color_scheme, AppColorScheme::Custom);
        // The own palette begins as the one used until now.
        let accent = settings.custom_app_colors.dark.get(AppColorRole::Accent);
        let usual = crate::theme::copied_app_palette(AppColorScheme::VsCode, true);
        assert_eq!(accent, usual.get(AppColorRole::Accent));
        assert!(accent.is_some());
    });

    press(visual, "right");
    draw(visual);
    assert!(radio_focused(visual, "Dustterm"));
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).settings_snapshot().unwrap().app_color_scheme),
        AppColorScheme::Dustterm
    );
}

#[gpui_kit::test]
fn app_color_scheme_choices_fit_the_settings_content_width(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    for window_size in [size(px(720.), px(600.)), size(px(1440.), px(900.))] {
        visual.simulate_resize(window_size);
        draw(visual);
        let clip = visual.update(|_, cx| panel.read(cx).content_scroll.bounds());
        let leading = target_geometry(visual, "settings-interface-language-select").0;
        let trailing = target_geometry(visual, "theme-system").0;
        let row_left = leading.left().to_f64();
        let row_right = trailing.right().to_f64();
        let mut widest_right = f64::MIN;
        let mut leftmost = f64::MAX;
        let mut widths = Vec::new();
        let mut rows = Vec::new();
        for selector in [
            "app-color-dustterm",
            "app-color-jetbrains",
            "app-color-fleet",
            "app-color-xcode",
            "app-color-claude",
            "app-color-vscode",
        ] {
            let bounds = target_geometry(visual, selector).0;
            assert!(
                bounds.left().to_f64() + 0.75 >= clip.left().to_f64()
                    && bounds.right().to_f64() <= clip.right().to_f64() + 0.75,
                "{selector} exceeds the content width at {window_size:?}: {bounds:?}, {clip:?}"
            );
            widest_right = widest_right.max(bounds.right().to_f64());
            leftmost = leftmost.min(bounds.left().to_f64());
            widths.push(bounds.size.width.to_f64());
            let top = bounds.top().to_f64();
            if !rows.iter().any(|row: &f64| (row - top).abs() <= 0.75) {
                rows.push(top);
            }
        }
        assert!(
            (leftmost - row_left).abs() <= 0.75 && (widest_right - row_right).abs() <= 0.75,
            "palette columns do not fill the row at {window_size:?}: left {leftmost} (expected {row_left}), right {widest_right} (expected {row_right})"
        );
        let narrowest = widths.iter().copied().fold(f64::MAX, f64::min);
        let widest = widths.iter().copied().fold(f64::MIN, f64::max);
        assert!(
            rows.len() == 2 && widest - narrowest <= 0.75,
            "palette columns are uneven at {window_size:?}: widths {widths:?}, rows {rows:?}"
        );
    }
}

#[gpui_kit::test]
fn background_controls_remain_available_and_toggle_persists(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1_280.), gpui_kit::px(1_600.)));
    visual.run_until_parked();
    let initial_enabled = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .background_enabled
    });
    assert!(
        !initial_enabled,
        "fixture starts with the background disabled"
    );

    for selector in [
        "background-path-control",
        "preferences-choose-background",
        "background-opacity-control",
        "background-fit-controls",
        "fit-cover",
        "fit-contain",
        "fit-tile",
    ] {
        assert_rendered(visual, selector);
    }

    click(visual, "preferences-background-enabled");
    pump_runtime(&runtime, visual);
    assert!(repository.snapshot().0.background_enabled);

    click(visual, "preferences-background-enabled");
    pump_runtime(&runtime, visual);
    assert!(!repository.snapshot().0.background_enabled);
    for selector in [
        "background-path-control",
        "preferences-choose-background",
        "background-opacity-control",
        "background-fit-controls",
    ] {
        assert_rendered(visual, selector);
    }
}

#[gpui_kit::test]
fn window_backdrop_choices_render_and_persist_without_blocking_opaque_preset(
    app: &mut TestAppContext,
) {
    let (runtime, panel, repository, visual) = fixture(app);
    let initial_backdrop = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .window_backdrop
    });
    assert_eq!(
        initial_backdrop,
        dustterm_application::preferences::WindowBackdrop::Blurred
    );

    for selector in [
        "window-backdrop-controls",
        "backdrop-blurred",
        "backdrop-transparent",
    ] {
        assert_rendered(visual, selector);
    }

    click(visual, "backdrop-transparent");
    pump_runtime(&runtime, visual);
    assert_eq!(
        repository.snapshot().0.window_backdrop,
        dustterm_application::preferences::WindowBackdrop::Transparent
    );

    click(visual, "backdrop-blurred");
    pump_runtime(&runtime, visual);
    assert_eq!(
        repository.snapshot().0.window_backdrop,
        dustterm_application::preferences::WindowBackdrop::Blurred
    );
}

#[gpui_kit::test]
fn command_suggestion_policy_and_provider_changes_persist(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-suggestions");
    assert_rendered(visual, "suggestions-enabled");

    click(visual, "suggestions-enabled");
    click(visual, "suggestion-remote-probe");
    click(visual, "suggestion-provider-git");

    let edited = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .terminal
            .inline_suggestion
    });
    assert!(!edited.enabled);
    assert_eq!(
        edited.presentation,
        dustterm_application::preferences::TerminalCommandSuggestionPresentation::Off
    );
    assert!(!edited.remote_probe_enabled);
    assert_eq!(
        edited.remote_refresh,
        dustterm_application::preferences::TerminalCommandSuggestionRemoteRefresh::Off
    );
    assert!(!edited.providers.git);

    pump_runtime(&runtime, visual);
    let persisted = repository.snapshot().0.terminal.inline_suggestion;
    assert!(!persisted.enabled);
    assert_eq!(
        persisted.presentation,
        dustterm_application::preferences::TerminalCommandSuggestionPresentation::Off
    );
    assert!(!persisted.remote_probe_enabled);
    assert_eq!(
        persisted.remote_refresh,
        dustterm_application::preferences::TerminalCommandSuggestionRemoteRefresh::Off
    );
    assert!(!persisted.providers.git);
}

#[gpui_kit::test]
fn command_suggestion_selects_update_and_persist_values(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-suggestions");

    click(visual, "suggestion-presentation");
    visual.simulate_keystrokes("down enter");
    draw(visual);
    let presentation = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .terminal
            .inline_suggestion
    });
    assert_eq!(
        presentation.presentation,
        dustterm_application::preferences::TerminalCommandSuggestionPresentation::Inline
    );
    assert!(presentation.enabled);

    click(visual, "suggestion-accept-key");
    visual.simulate_keystrokes("down enter");
    draw(visual);
    let accept_key = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings remain loaded")
            .terminal
            .inline_suggestion
            .accept_key
    });
    assert_eq!(
        accept_key,
        dustterm_application::preferences::TerminalInlineSuggestionAcceptKey::Disabled
    );

    click(visual, "suggestion-remote-refresh");
    visual.simulate_keystrokes("down enter");
    draw(visual);
    let remote_refresh = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings remain loaded")
            .terminal
            .inline_suggestion
    });
    assert_eq!(
        remote_refresh.remote_refresh,
        dustterm_application::preferences::TerminalCommandSuggestionRemoteRefresh::Off
    );
    assert!(!remote_refresh.remote_probe_enabled);

    pump_runtime(&runtime, visual);
    let persisted = repository.snapshot().0.terminal.inline_suggestion;
    assert_eq!(
        persisted.presentation,
        dustterm_application::preferences::TerminalCommandSuggestionPresentation::Inline
    );
    assert!(persisted.enabled);
    assert_eq!(
        persisted.accept_key,
        dustterm_application::preferences::TerminalInlineSuggestionAcceptKey::Disabled
    );
    assert_eq!(
        persisted.remote_refresh,
        dustterm_application::preferences::TerminalCommandSuggestionRemoteRefresh::Off
    );
    assert!(!persisted.remote_probe_enabled);
}

#[gpui_kit::test]
fn keyword_editor_cancel_discards_only_the_local_rule_draft(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    let initial_rules = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .terminal
            .keyword_highlights
            .rules
            .len()
    });
    let (_, initial_saves) = repository.snapshot();

    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    assert_rendered(visual, "keyword-pattern-field");
    click(visual, "keyword-pattern-field");
    visual.simulate_input("settings-test-pattern");
    draw(visual);
    click(visual, "keyword-cancel");

    let rules_after_cancel = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings remain loaded")
            .terminal
            .keyword_highlights
            .rules
            .len()
    });
    assert_eq!(rules_after_cancel, initial_rules);
    assert_eq!(repository.snapshot().1, initial_saves);

    click(visual, "keyword-new");
    click(visual, "keyword-pattern-field");
    visual.simulate_input("settings-test-pattern");
    draw(visual);
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);

    let (persisted, saves) = repository.snapshot();
    assert_eq!(saves, initial_saves + 1);
    assert_eq!(
        persisted.terminal.keyword_highlights.rules.len(),
        initial_rules + 1
    );
}

#[gpui_kit::test]
fn deleting_keyword_rule_syncs_remaining_inputs_before_the_next_save(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-keywords");

    let first_pattern = "delete-regression-first";
    let first_note = "first rule note";
    let remaining_pattern = "delete-regression-remaining";
    let remaining_note = "remaining rule note";
    let edited_pattern = "delete-regression-edited";
    let edited_note = "edited remaining rule note";
    create_keyword_rule(&runtime, visual, first_pattern, first_note, None);
    create_keyword_rule(
        &runtime,
        visual,
        remaining_pattern,
        remaining_note,
        Some("keyword-save"),
    );

    let saved_rules = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(saved_rules.len(), 2);
    let first_id = saved_rules
        .iter()
        .find(|rule| rule.pattern == first_pattern)
        .expect("first rule was saved")
        .id
        .clone();
    let remaining_id = saved_rules
        .iter()
        .find(|rule| rule.pattern == remaining_pattern)
        .expect("remaining rule was saved")
        .id
        .clone();

    let first_row = format!("keyword-rule-{first_id}");
    scroll_until_visible(visual, &first_row, "keyword-save", 8.);
    click(visual, &first_row);
    scroll_until_visible(visual, "keyword-delete", &first_row, -8.);
    click(visual, "keyword-delete");

    let displayed_pattern = observed_element(visual, "keyword-pattern-field");
    let displayed_note = observed_element(visual, "keyword-note-field");
    assert_eq!(displayed_pattern.value(), Some(remaining_pattern));
    assert_eq!(displayed_note.value(), Some(remaining_note));

    pump_runtime(&runtime, visual);
    let after_delete = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(after_delete.len(), 1);
    assert_eq!(after_delete[0].id, remaining_id);

    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-delete",
        8.,
        edited_pattern,
    );
    replace_keyword_field(
        visual,
        "keyword-note-field",
        "keyword-pattern-field",
        -8.,
        edited_note,
    );
    scroll_until_visible(visual, "keyword-save", "keyword-note-field", -8.);
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);

    let final_rules = repository.snapshot().0.terminal.keyword_highlights.rules;
    assert_eq!(final_rules.len(), 1);
    assert_eq!(final_rules[0].id, remaining_id);
    assert_eq!(final_rules[0].pattern, edited_pattern);
    assert_eq!(final_rules[0].note, edited_note);
    assert!(!final_rules.iter().any(|rule| rule.id == first_id));
    let panel_rules = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings remain loaded")
            .terminal
            .keyword_highlights
            .rules
            .clone()
    });
    assert_eq!(panel_rules, final_rules);
}

#[gpui_kit::test]
fn keyword_custom_colors_route_hex_picker_and_reset_to_distinct_targets(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    let initial_saves = repository.snapshot().1;
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-new",
        -8.,
        "color-routing-test",
    );
    replace_keyword_field(
        visual,
        "keyword-note-field",
        "keyword-pattern-field",
        -8.,
        "independent theme colors",
    );
    scroll_until_visible(visual, "keyword-mode-WholeWord", "keyword-note-field", -8.);
    click(visual, "keyword-mode-WholeWord");
    click(visual, "keyword-case-sensitive");
    scroll_until_visible(
        visual,
        "keyword-style-Custom",
        "keyword-case-sensitive",
        -8.,
    );
    click(visual, "keyword-style-Custom");

    replace_keyword_field(
        visual,
        "keyword-color-field-light-foreground",
        "keyword-style-Custom",
        -8.,
        "#112233",
    );
    replace_keyword_field(
        visual,
        "keyword-color-field-light-background",
        "keyword-color-field-light-foreground",
        -8.,
        "#445566",
    );
    replace_keyword_field(
        visual,
        "keyword-color-field-dark-foreground",
        "keyword-color-field-light-background",
        -8.,
        "#778899",
    );

    let dark_background_picker = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .colors
            .iter()
            .find(|field| field.target.id_part() == "dark-background")
            .expect("dark background ColorPicker exists")
            .picker
            .clone()
    });
    scroll_until_visible(
        visual,
        "keyword-color-picker-dark-background",
        "keyword-color-field-dark-foreground",
        -8.,
    );
    click(visual, "keyword-color-picker-dark-background");
    assert!(visual.update(|_, cx| dark_background_picker.read(cx).is_open()));
    let picker_color = hsla(0., 1., 0.5, 1.);
    visual.update(|window, cx| {
        dark_background_picker.update(cx, |picker, cx| {
            picker.select_color(picker_color, window, cx);
        });
    });
    draw(visual);
    let dark_background_value = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .colors
            .iter()
            .find(|field| field.target.id_part() == "dark-background")
            .expect("dark background color input exists")
            .input
            .read(cx)
            .value()
    });
    assert_eq!(dark_background_value, "#FF0000");

    scroll_until_visible(
        visual,
        "keyword-color-reset-light-foreground",
        "keyword-color-field-dark-background",
        8.,
    );
    click(visual, "keyword-color-reset-light-foreground");
    let draft = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .expect("rule editor remains open")
            .draft
            .clone()
    });
    let draft_colors = draft.custom_colors.as_ref().expect("custom colors exist");
    assert_eq!(draft_colors.light.foreground, None);
    assert_eq!(draft_colors.light.background.as_deref(), Some("#445566"));
    assert_eq!(draft_colors.dark.foreground.as_deref(), Some("#778899"));
    assert_eq!(draft_colors.dark.background.as_deref(), Some("#FF0000"));

    scroll_until_visible(
        visual,
        "keyword-save",
        "keyword-color-field-light-foreground",
        -8.,
    );
    click(visual, "keyword-save");
    pump_runtime(&runtime, visual);

    let (persisted, save_count) = repository.snapshot();
    assert_eq!(save_count, initial_saves + 1);
    let rules = &persisted.terminal.keyword_highlights.rules;
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].pattern, "color-routing-test");
    assert_eq!(
        rules[0].match_mode,
        dustterm_application::preferences::TerminalKeywordHighlightMatchMode::WholeWord
    );
    assert!(rules[0].case_sensitive);
    assert_eq!(
        rules[0].style,
        dustterm_application::preferences::TerminalKeywordHighlightStyle::Custom
    );
    let saved_colors = rules[0]
        .custom_colors
        .as_ref()
        .expect("saved custom colors");
    assert_eq!(saved_colors.light.foreground, None);
    assert_eq!(saved_colors.light.background.as_deref(), Some("#445566"));
    assert_eq!(saved_colors.dark.foreground.as_deref(), Some("#778899"));
    assert_eq!(saved_colors.dark.background.as_deref(), Some("#FF0000"));
}

#[gpui_kit::test]
fn escape_dismisses_keyword_color_picker_without_cancelling_rule_editor(app: &mut TestAppContext) {
    let (_runtime, panel, repository, visual) = fixture(app);
    let initial_saves = repository.snapshot().1;
    click(visual, "preferences-nav-keywords");
    click(visual, "keyword-new");
    replace_keyword_field(
        visual,
        "keyword-pattern-field",
        "keyword-new",
        -8.,
        "escape-preserves-draft",
    );
    scroll_until_visible(visual, "keyword-style-Custom", "keyword-pattern-field", -8.);
    click(visual, "keyword-style-Custom");
    replace_keyword_field(
        visual,
        "keyword-color-field-light-foreground",
        "keyword-style-Custom",
        -8.,
        "#AABBCC",
    );

    let dark_background_picker = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .colors
            .iter()
            .find(|field| field.target.id_part() == "dark-background")
            .expect("dark background ColorPicker exists")
            .picker
            .clone()
    });
    scroll_until_visible(
        visual,
        "keyword-color-picker-dark-background",
        "keyword-color-field-light-foreground",
        -8.,
    );
    click(visual, "keyword-color-picker-dark-background");
    assert!(visual.update(|_, cx| dark_background_picker.read(cx).is_open()));

    visual.simulate_keystrokes("escape");
    draw(visual);

    assert!(!visual.update(|_, cx| dark_background_picker.read(cx).is_open()));
    let draft = visual.update(|_, cx| {
        panel
            .read(cx)
            .keyword_editor
            .session
            .as_ref()
            .expect("Escape must leave the rule editor open")
            .draft
            .clone()
    });
    assert_eq!(draft.pattern, "escape-preserves-draft");
    assert_eq!(
        draft
            .custom_colors
            .as_ref()
            .and_then(|colors| colors.light.foreground.as_deref()),
        Some("#AABBCC")
    );
    assert_eq!(repository.snapshot().1, initial_saves);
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
fn shortcut_platform_tabs_record_and_reset_their_own_binding(app: &mut TestAppContext) {
    let (runtime, _panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-shortcuts");
    for platform in ["windows", "linux", "macos"] {
        assert_rendered(visual, &format!("settings-shortcut-platform-{platform}"));
    }

    let settings_open = |persisted: &SettingsSnapshot| {
        persisted
            .keybindings
            .iter()
            .find(|binding| binding.action == "settings.open")
            .cloned()
            .expect("settings.open binding exists")
    };
    let defaults = SettingsSnapshot::default();
    let default_settings_open = settings_open(&defaults);

    for platform in ["linux", "macos"] {
        let platform_selector = format!("settings-shortcut-platform-{platform}");
        let record = format!("shortcut-record-settings.open-{platform}");
        let confirm = format!("shortcut-confirm-settings.open-{platform}");
        scroll_until_visible(visual, &platform_selector, "settings-shortcut-header", -8.);
        click(visual, &platform_selector);
        let before = settings_open(&repository.snapshot().0);
        scroll_until_visible(visual, &record, &platform_selector, -8.);
        assert_rendered(visual, &record);
        click(visual, &record);
        visual.simulate_keystrokes("ctrl-shift-f12");
        draw(visual);
        click(visual, &confirm);
        pump_runtime(&runtime, visual);

        let recorded = settings_open(&repository.snapshot().0);
        match platform {
            "linux" => {
                assert_eq!(recorded.linux_binding.as_deref(), Some("ctrl-shift-f12"));
                assert_eq!(recorded.windows_binding, before.windows_binding);
                assert_eq!(recorded.mac_binding, before.mac_binding);
            }
            _ => {
                assert_eq!(recorded.mac_binding, "ctrl-shift-f12");
                assert_eq!(recorded.windows_binding, before.windows_binding);
                assert_eq!(recorded.linux_binding, before.linux_binding);
            }
        }
    }
    assert!(repository.snapshot().1 >= 2);

    for platform in ["linux", "macos"] {
        let platform_selector = format!("settings-shortcut-platform-{platform}");
        scroll_until_visible(visual, &platform_selector, "settings-shortcut-header", -8.);
        click(visual, &platform_selector);
        let before_reset = settings_open(&repository.snapshot().0);
        click(visual, "shortcut-reset-settings.open");
        pump_runtime(&runtime, visual);
        let reset = settings_open(&repository.snapshot().0);
        match platform {
            "linux" => {
                assert_eq!(reset.linux_binding, default_settings_open.linux_binding);
                assert_eq!(reset.mac_binding, before_reset.mac_binding);
            }
            _ => {
                assert_eq!(reset.mac_binding, default_settings_open.mac_binding);
                assert_eq!(reset.linux_binding, before_reset.linux_binding);
            }
        }
        assert_eq!(reset.windows_binding, before_reset.windows_binding);
    }

    scroll_until_visible(
        visual,
        "settings-shortcut-platform-windows",
        "settings-shortcut-header",
        8.,
    );
    click(visual, "settings-shortcut-platform-windows");
    assert_rendered(visual, "shortcut-record-settings.open-windows");
}

#[gpui_kit::test]
fn shortcut_recording_confirms_chords_and_preserves_binding_on_cancel(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-shortcuts");
    let (platform, first, second) = if cfg!(target_os = "macos") {
        ("macos", "cmd-shift-f12", "cmd-shift-f11")
    } else if cfg!(target_os = "linux") {
        ("linux", "ctrl-shift-f12", "ctrl-shift-f11")
    } else {
        ("windows", "ctrl-shift-f12", "ctrl-shift-f11")
    };
    let record = format!("shortcut-record-settings.open-{platform}");
    let add = format!("shortcut-add-stroke-settings.open-{platform}");
    let confirm = format!("shortcut-confirm-settings.open-{platform}");
    scroll_until_visible(visual, &record, "settings-shortcut-header", -8.);
    click(visual, &record);
    visual.simulate_keystrokes(first);
    draw(visual);
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .shortcut_capture
            .as_ref()
            .is_some_and(|capture| !capture.recording)
    }));
    assert_eq!(
        repository.snapshot().1,
        0,
        "recording is not a settings edit"
    );
    click(visual, &add);
    visual.simulate_keystrokes(second);
    draw(visual);
    click(visual, &confirm);
    pump_runtime(&runtime, visual);
    let selected_binding = |settings: &SettingsSnapshot| {
        let binding = settings
            .keybindings
            .iter()
            .find(|binding| binding.action == "settings.open")
            .unwrap();
        match platform {
            "macos" => binding.mac_binding.clone(),
            "linux" => binding.linux_binding.clone().unwrap_or_default(),
            _ => binding.windows_binding.clone(),
        }
    };
    let expected = format!("{first} {second}");
    assert_eq!(selected_binding(&repository.snapshot().0), expected);

    scroll_until_visible(visual, &record, "settings-shortcut-header", -8.);
    click(visual, &record);
    visual.simulate_keystrokes(first);
    visual.simulate_keystrokes("tab");
    assert!(visual.update(|_, cx| panel.read(cx).shortcut_capture.is_some()));
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(visual.update(|_, cx| panel.read(cx).shortcut_capture.is_none()));
    assert_eq!(selected_binding(&repository.snapshot().0), expected);
}

#[gpui_kit::test]
fn shortcut_recording_rejects_existing_binding_without_saving(app: &mut TestAppContext) {
    let (_runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-shortcuts");
    let (platform, conflict) = if cfg!(target_os = "macos") {
        ("macos", "cmd-shift-t")
    } else if cfg!(target_os = "linux") {
        ("linux", "ctrl-shift-t")
    } else {
        ("windows", "ctrl-shift-t")
    };
    let record = format!("shortcut-record-settings.open-{platform}");
    let confirm = format!("shortcut-confirm-settings.open-{platform}");
    scroll_until_visible(visual, &record, "settings-shortcut-header", -8.);
    click(visual, &record);
    visual.simulate_keystrokes(conflict);
    draw(visual);
    click(visual, &confirm);
    assert!(visual.update(|_, cx| {
        panel
            .read(cx)
            .shortcut_capture
            .as_ref()
            .is_some_and(|capture| capture.error.is_some())
    }));
    assert_eq!(repository.snapshot().1, 0);
}

#[gpui_kit::test]
fn shortcut_list_matches_main_catalog_and_preserves_gpui_bindings(app: &mut TestAppContext) {
    let (_runtime, panel, _repository, visual) = fixture(app);
    click(visual, "preferences-nav-shortcuts");

    let expected_order = [
        "settings.open",
        "settings.keybindings",
        "terminal.focus",
        "tool.system",
        "tool.sftp",
        "tool.ports",
        "tool.snippets",
        "tool.logs",
        "terminal.closePane",
        "terminal.newTab",
        "terminal.closeTab",
        "terminal.splitHorizontal",
        "terminal.splitVertical",
        "terminal.previousTab",
        "terminal.nextTab",
    ];
    let row_tops = expected_order
        .iter()
        .map(|action| {
            observed_element(visual, &format!("shortcut-row-{action}"))
                .bounds()
                .top()
                .to_f64()
        })
        .collect::<Vec<_>>();
    assert!(
        row_tops.windows(2).all(|pair| pair[0] < pair[1]),
        "main shortcut rows follow grouped catalog order"
    );

    for action in GPUI_ONLY_SHORTCUT_ACTIONS {
        let _ = observed_element(visual, &format!("shortcut-row-{action}"));
    }
    let configured_actions = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .keybindings
            .iter()
            .map(|binding| binding.action.clone())
            .collect::<Vec<_>>()
    });
    assert!(GPUI_ONLY_SHORTCUT_ACTIONS.iter().all(|action| {
        configured_actions
            .iter()
            .any(|configured| configured.as_str() == *action)
    }));
}

#[test]
fn main_shortcut_projection_preserves_catalog_and_runtime_actions() {
    let expected = [
        "settings.open",
        "settings.keybindings",
        "terminal.focus",
        "terminal.newTab",
        "terminal.closeTab",
        "terminal.closePane",
        "terminal.splitHorizontal",
        "terminal.splitVertical",
        "terminal.previousTab",
        "terminal.nextTab",
        "tool.system",
        "tool.sftp",
        "tool.ports",
        "tool.snippets",
        "tool.logs",
    ];
    let actual = MAIN_SHORTCUT_PRESENTATIONS
        .iter()
        .map(|presentation| presentation.action)
        .collect::<Vec<_>>();

    assert_eq!(actual, expected.to_vec());
    for (index, action) in expected.iter().copied().enumerate() {
        assert_eq!(main_shortcut_order(action), Some(index));
    }
    for action in GPUI_ONLY_SHORTCUT_ACTIONS {
        assert!(main_settings_shortcut_visible(action));
        assert!(
            SettingsSnapshot::default()
                .keybindings
                .iter()
                .any(|binding| binding.action == action)
        );
    }
    assert!(main_settings_shortcut_visible("custom.provider.action"));
    assert_eq!(main_shortcut_order("custom.provider.action"), None);

    let command_history =
        main_shortcut_presentation("tool.logs").expect("main includes command history");
    assert_eq!(command_history.label_en, "Open command history");
    assert_eq!(command_history.description_en, "Open the current terminal's command history.");
}

#[test]
fn shortcut_display_uses_consistent_platform_notation() {
    assert_eq!(
        display_shortcut("ctrl-shift-f12", KeyboardPlatform::Windows),
        "Ctrl+Shift+F12"
    );
    assert_eq!(
        display_shortcut("Cmd+Shift+[", KeyboardPlatform::Mac),
        "Cmd+Shift+["
    );
    assert_eq!(
        display_shortcut("ctrl-alt-down", KeyboardPlatform::Linux),
        "Ctrl+Alt+Down"
    );
    assert_eq!(
        display_shortcut("Option+F12", KeyboardPlatform::Mac),
        "Option+F12"
    );
    assert_eq!(
        display_shortcut("ctrl-space", KeyboardPlatform::Windows),
        "Ctrl+Space"
    );
    assert_eq!(
        display_shortcut("ctrl-shift-f11 ctrl-shift-f12", KeyboardPlatform::Windows),
        "Ctrl+Shift+F11 Ctrl+Shift+F12"
    );
    assert_eq!(
        display_shortcut("not-a-key", KeyboardPlatform::Windows),
        "not-a-key"
    );
}

#[test]
fn shortcut_scope_projection_only_overrides_catalogued_actions() {
    assert!(matches!(
        shortcut_display_scope("terminal.newTab", KeybindingScope::Global),
        KeybindingScope::Global
    ));
    assert!(matches!(
        shortcut_display_scope("custom.provider.action", KeybindingScope::Terminal),
        KeybindingScope::Terminal
    ));
}

#[test]
fn repository_label_hides_transport_and_clone_suffix() {
    assert_eq!(
        display_repository_url("https://github.com/cosmicDustOfLightLength/Dustterm.git"),
        "https://github.com/cosmicDustOfLightLength/Dustterm"
    );
}

#[gpui_kit::test]
fn desktop_notification_controls_and_advanced_disclosure_work(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-desktop");
    assert_rendered(visual, "desktop-notifications-enabled");
    assert_not_rendered(visual, "desktop-duration-threshold");

    click(visual, "desktop-policy-row-desktop-notifications-enabled");
    click(visual, "desktop-notifications-background-only");
    click(visual, "desktop-notifications-important-only");
    click(visual, "desktop-notifications-advanced-toggle");
    assert_rendered(visual, "desktop-duration-threshold");
    assert_rendered(visual, "desktop-event-throttle");

    let edited = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .desktop_notifications
    });
    assert!(edited.enabled);
    assert!(!edited.background_only);
    assert!(edited.important_only);

    pump_runtime(&runtime, visual);
    let persisted = repository.snapshot().0.desktop_notifications;
    assert!(persisted.enabled);
    assert!(!persisted.background_only);
    assert!(persisted.important_only);

    click(visual, "desktop-notifications-advanced-toggle");
    assert_not_rendered(visual, "desktop-duration-threshold");
    assert_not_rendered(visual, "desktop-event-throttle");
}

#[gpui_kit::test]
fn sftp_numeric_input_persists_and_advanced_controls_toggle(app: &mut TestAppContext) {
    let (runtime, panel, repository, visual) = fixture(app);
    click(visual, "preferences-nav-sftp");

    click(visual, "sftp-global-transfers");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("6");
    draw(visual);
    let global_transfers = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings loaded")
            .sftp
            .global_transfers
    });
    assert_eq!(global_transfers, 6);

    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.sftp.global_transfers, 6);

    click(visual, "preferences-sftp-advanced");
    assert_rendered(visual, "sftp-pipeline-depth");
    click(visual, "sftp-packet-bytes");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input("0.125");
    draw(visual);
    let packet_bytes = visual.update(|_, cx| {
        panel
            .read(cx)
            .settings_snapshot()
            .expect("settings remain loaded")
            .sftp
            .packet_bytes
    });
    assert_eq!(packet_bytes, 131_072);

    pump_runtime(&runtime, visual);
    assert_eq!(repository.snapshot().0.sftp.packet_bytes, 131_072);

    click(visual, "preferences-sftp-advanced");
    assert_not_rendered(visual, "sftp-pipeline-depth");
}

