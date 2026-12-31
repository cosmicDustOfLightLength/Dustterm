//! Settings panel: use cases, drafts and recovery.

use std::collections::BTreeMap;

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    SharedString, Subscription, Window,
    component::{
        input::{InputEvent, InputState, TextareaState},
        searchable_list::SearchableListItem,
        select::{SelectEvent, SelectState},
        slider::{SliderEvent, SliderState, SliderValue},
    },
};
use dustterm_application::{
    AppError, ApplicationTaskExecutor, PublicErrorCode,
    configuration_changes::ConfigurationChangeService,
    configuration_directory::ConfigurationDirectoryService,
    connections::credentials::{VaultKeyAvailability, VaultKeyManagementService},
    connections::management::HostManagementService,
    preferences::settings::{MAX_INTERFACE_SCALE, MIN_INTERFACE_SCALE},
    preferences::{
        InterfaceLanguage, PreferencesService, ProfileDraft, ProfileService, SettingsSnapshot,
        TerminalColorScheme, VersionedProfile,
        VersionedSettings, WorkbenchLayoutSettings,
    },
};
use crate::features::connections::serial_lamps::LampPreview;
use dustterm_domain::preferences::{
    ConfigRevision, ConfigurationIssueKind, ConfigurationRecoveryState, TerminalProfile,
};
use tokio_util::sync::CancellationToken;

use super::{ConfigDraft, DraftSnapshot, ProfileIssue, SettingsIssue};

#[path = "panel/autosave.rs"]
mod autosave;
#[path = "panel/changes.rs"]
mod changes;
#[path = "panel/close.rs"]
mod close;
#[path = "panel/color_sampling.rs"]
mod color_sampling;
pub(super) mod color_fields;
#[path = "panel/connectivity.rs"]
mod connectivity;
#[path = "panel/desktop_about.rs"]
mod desktop_about;
#[path = "panel/forms.rs"]
mod forms;
#[path = "panel/profile_scan.rs"]
mod profile_scan;
#[path = "panel/profiles.rs"]
mod profiles;
#[path = "panel/recovery.rs"]
mod recovery;
#[path = "panel/settings.rs"]
mod settings;
#[path = "panel/shortcut_capture.rs"]
mod shortcut_capture;
#[path = "panel/terminal.rs"]
pub(super) mod terminal;
#[path = "panel/vault.rs"]
mod vault;
#[path = "panel/vault_protection.rs"]
mod vault_protection;
#[path = "panel/workbench_layout.rs"]
mod workbench_layout;
use forms::{set_input, set_textarea};

#[derive(Clone, Debug, PartialEq)]
pub enum PreferencesEvent {
    ProfilesChanged,
    SettingsLoaded(SettingsSnapshot),
    SettingsPreview(SettingsSnapshot),
    SettingsSaved(SettingsSnapshot),
    WorkbenchLayoutPersisted {
        request_id: u64,
        layout: WorkbenchLayoutSettings,
    },
    WorkbenchLayoutSaveFailed {
        request_id: u64,
        code: PublicErrorCode,
        message: String,
    },
    CloseRequested,
    ReturnToHostEditorRequested,
    LeaveConfirmationChanged,
    QuitConfirmationRequested,
    QuitConfirmed,
    QuitCancelled,
    QuitDeferred { message: String },
    /// Closes the program; the downloaded update is installed afterwards.
    InstallUpdateRequested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsSuccessStatus {
    Saved,
    Reloaded,
}

impl SettingsSuccessStatus {
    pub(super) fn message(self, language: crate::locale::UiLanguage) -> &'static str {
        match (self, language) {
            (Self::Saved, crate::locale::UiLanguage::EnUs) => "Settings saved",
            (Self::Reloaded, crate::locale::UiLanguage::EnUs) => "Settings reloaded.",
            (Self::Saved, crate::locale::UiLanguage::PlPl) => "Ustawienia zapisano",
            (Self::Reloaded, crate::locale::UiLanguage::PlPl) => "Ustawienia wczytano ponownie.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecoveryDirectoryStatus {
    Requesting,
    Accepted,
    Failed(String),
}

#[derive(Clone)]
pub(super) struct InterfaceLanguageOption {
    value: InterfaceLanguage,
}

impl SearchableListItem for InterfaceLanguageOption {
    type Value = InterfaceLanguage;

    fn title(&self) -> SharedString {
        match self.value {
            InterfaceLanguage::System => crate::locale::text("System"),
            InterfaceLanguage::EnUs => crate::locale::text("English"),
            InterfaceLanguage::PlPl => crate::locale::text("Polish"),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

fn interface_language_options() -> Vec<InterfaceLanguageOption> {
    [
        InterfaceLanguage::System,
        InterfaceLanguage::EnUs,
        InterfaceLanguage::PlPl,
    ]
    .into_iter()
    .map(|value| InterfaceLanguageOption { value })
    .collect()
}

pub(super) fn keyboard_platform() -> super::KeyboardPlatform {
    #[cfg(target_os = "macos")]
    {
        super::KeyboardPlatform::Mac
    }
    #[cfg(target_os = "windows")]
    {
        super::KeyboardPlatform::Windows
    }
    #[cfg(target_os = "linux")]
    {
        super::KeyboardPlatform::Linux
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        super::KeyboardPlatform::Windows
    }
}

pub(super) fn localized_error(error: &AppError) -> String {
    let english = match error.public_code() {
        PublicErrorCode::Invalid => "The input is invalid. Review the field guidance.",
        PublicErrorCode::NotFound => "The item no longer exists. Reload and try again.",
        PublicErrorCode::Unsupported | PublicErrorCode::CapabilityNotSupported => {
            "This operation is not supported in the current context."
        }
        PublicErrorCode::Conflict => {
            "The configuration changed externally. Reload it before continuing."
        }
        PublicErrorCode::Cancelled => "The operation was cancelled.",
        PublicErrorCode::Infrastructure => {
            "A storage or system operation failed. Check availability and try again."
        }
        PublicErrorCode::OutcomeUnknown => {
            "The result is unknown. Read the affected state back before retrying."
        }
        PublicErrorCode::AuthenticationFailed => "Authentication failed.",
        PublicErrorCode::Timeout => "The operation timed out.",
        PublicErrorCode::RemoteExit => "The remote command exited.",
        PublicErrorCode::ConfigurationCorrupt => {
            "The configuration is damaged and requires recovery."
        }
    };
    crate::locale::text(english).to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreferencesSection {
    Appearance,
    Toolbar,
    Terminal,
    KeywordHighlights,
    CommandSuggestions,
    Sftp,
    SerialPorts,
    Android,
    Desktop,
    About,
    Shortcuts,
    Profiles,
    DataAndKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsTextField {
    FontFamily,
    FontFallbacks,
    MinimumContrast,
    BackgroundCommandNotifySeconds,
    FontSize,
    LineHeight,
    Scrollback,
    BackgroundPath,
    BackgroundOpacity,
    WindowOpacity,
    SftpGlobalTransfers,
    SftpHostTransfers,
    SftpPipelineDepth,
    SftpPacketBytes,
    SftpIdleTimeout,
    SerialLampBlink,
    AndroidLampBlink,
    AdbPath,
    SerialGroupName,
    AndroidGroupName,
    NotificationMinDuration,
    NotificationThrottle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileTextField {
    Name,
    Shell,
    WorkingDirectory,
    Arguments,
    Environment,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShortcutBindingField {
    Windows,
    Linux,
    Mac,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::features::preferences) enum ShortcutBindingUpdate {
    Set(String),
    Inherit,
}

impl ShortcutBindingField {
    pub(super) const fn from_editor_platform(platform: super::KeyboardPlatform) -> Self {
        match platform {
            super::KeyboardPlatform::Windows => Self::Windows,
            super::KeyboardPlatform::Linux => Self::Linux,
            super::KeyboardPlatform::Mac => Self::Mac,
        }
    }

    pub(super) const fn editor_platform(self) -> super::KeyboardPlatform {
        match self {
            Self::Windows => super::KeyboardPlatform::Windows,
            Self::Linux => super::KeyboardPlatform::Linux,
            Self::Mac => super::KeyboardPlatform::Mac,
        }
    }

    pub(super) const fn platform(self) -> crate::keybindings::KeybindingPlatform {
        match self {
            Self::Windows => crate::keybindings::KeybindingPlatform::Windows,
            Self::Linux => crate::keybindings::KeybindingPlatform::Linux,
            Self::Mac => crate::keybindings::KeybindingPlatform::Mac,
        }
    }

    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Mac => "macos",
        }
    }
}

pub(super) struct SettingsInputs {
    pub(super) font_family: Entity<InputState>,
    pub(super) font_fallbacks: Entity<InputState>,
    pub(super) minimum_contrast: Entity<InputState>,
    pub(super) background_command_notify_seconds: Entity<InputState>,
    pub(super) font_size: Entity<InputState>,
    pub(super) line_height: Entity<InputState>,
    pub(super) scrollback: Entity<InputState>,
    pub(super) background_path: Entity<InputState>,
    pub(super) background_opacity: Entity<InputState>,
    pub(super) window_opacity: Entity<InputState>,
    pub(super) sftp_global_transfers: Entity<InputState>,
    pub(super) sftp_host_transfers: Entity<InputState>,
    pub(super) sftp_pipeline_depth: Entity<InputState>,
    pub(super) sftp_packet_bytes: Entity<InputState>,
    pub(super) sftp_idle_timeout: Entity<InputState>,
    pub(super) serial_lamp_blink: Entity<InputState>,
    pub(super) android_lamp_blink: Entity<InputState>,
    pub(super) adb_path: Entity<InputState>,
    pub(super) serial_group_name: Entity<InputState>,
    pub(super) android_group_name: Entity<InputState>,
    pub(super) serial_group_icon:
        Entity<crate::features::connections::host_icon_select::HostIconSelect>,
    pub(super) android_group_icon:
        Entity<crate::features::connections::host_icon_select::HostIconSelect>,
    pub(super) open_tab_icon:
        Entity<crate::features::connections::host_icon_select::HostIconSelect>,
    pub(super) notification_min_duration: Entity<InputState>,
    pub(super) notification_throttle: Entity<InputState>,
}

pub(super) struct ProfileInputs {
    pub(super) name: Entity<InputState>,
    pub(super) shell: Entity<InputState>,
    pub(super) working_directory: Entity<InputState>,
    pub(super) arguments: Entity<TextareaState>,
    pub(super) environment: Entity<TextareaState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaveConfirmation {
    Close,
    ProfileSwitch,
    ProfileReload,
    ProfileDelete,
    Quit,
}

pub(super) struct PendingProfileDelete {
    pub(super) id: String,
    pub(super) revision: ConfigRevision,
    pub(super) name: String,
}

pub(super) struct LeaveConfirmationFocus {
    pub(super) container: FocusHandle,
    pub(super) keep_editing: FocusHandle,
    pub(super) discard: FocusHandle,
    return_focus: Option<FocusHandle>,
    generation: u64,
}

impl LeaveConfirmationFocus {
    fn new(cx: &mut Context<PreferencesPanel>) -> Self {
        Self {
            container: cx.focus_handle(),
            keep_editing: cx.focus_handle().tab_stop(true),
            discard: cx.focus_handle().tab_stop(true),
            return_focus: None,
            generation: 0,
        }
    }
}

pub struct PreferencesPanel {
    screen_color_sampling: color_sampling::ScreenColorSamplingState,
    settings_autosave: autosave::SettingsAutosaveState,
    pub(super) keyword_editor: terminal::KeywordEditorState,
    pub(super) color_fields: Vec<color_fields::ColorField>,
    pub(super) suggestion_selects: terminal::SuggestionSelects,
    pub(super) connectivity: connectivity::ConnectivityState,
    pub(super) vault_protection: vault_protection::VaultProtectionState,
    pub(super) desktop_about: desktop_about::DesktopAboutState,
    pub(super) updates: Option<Entity<crate::features::updates::Updates>>,
    /// The found `adb`; the outer `None` means that nobody has looked yet.
    pub(super) adb: Option<Option<dustterm_application::connections::android::AdbProgram>>,
    pub(super) shortcut_platform: super::KeyboardPlatform,
    pub(super) shortcut_capture: Option<shortcut_capture::ShortcutCapture>,
    pub(super) shortcut_capture_subscription: Option<Subscription>,
    pub(super) shortcut_field_errors: BTreeMap<String, String>,
    preferences: PreferencesService,
    profiles: ProfileService,
    pub(super) host_management: Option<HostManagementService>,
    pub(super) vault_keys: Option<VaultKeyManagementService>,
    pub(super) configuration_changes: Option<ConfigurationChangeService>,
    pub(super) configuration_directory: Option<ConfigurationDirectoryService>,
    pub(super) recovery_directory_status: Option<RecoveryDirectoryStatus>,
    configuration_change_cancellation: CancellationToken,
    pub(super) executor: ApplicationTaskExecutor,
    pub(super) recovery: ConfigurationRecoveryState,
    pub(super) theme_mode: super::ThemeMode,
    pub(super) settings: Option<ConfigDraft<SettingsSnapshot, Option<ConfigRevision>>>,
    pub(super) profile_rows: Vec<VersionedProfile>,
    pub(super) profile_draft: Option<ConfigDraft<ProfileDraft, Option<ConfigRevision>>>,
    pub(super) selected_profile_id: Option<String>,
    pub(super) selected_profile_is_default: bool,
    pub(super) profile_operation_running: bool,
    pub(super) profile_scan: profile_scan::ProfileScanState,
    pub(super) profile_advanced_open: bool,
    pub(super) profile_default_outcome_unknown: bool,
    pub(super) profile_delete_outcome_unknown: bool,
    pub(super) profile_unknown_readback: Option<Option<VersionedProfile>>,
    pub(super) section: PreferencesSection,
    pub(super) return_to_host_editor: bool,
    pub(super) navigation_search: Entity<InputState>,
    pub(super) navigation_search_query: String,
    pub(super) selected_navigation_target: Option<String>,
    pub(super) pending_navigation_search_scroll: Option<usize>,
    pub(super) _navigation_search_subscription: Subscription,
    pub(super) interface_language_select: Entity<SelectState<Vec<InterfaceLanguageOption>>>,
    pub(super) background_opacity_slider: Entity<SliderState>,
    pub(super) window_opacity_slider: Entity<SliderState>,
    pub(super) interface_scale_slider: Entity<SliderState>,
    pub(super) lamp_preview: Entity<LampPreview>,
    pub(super) _appearance_control_subscriptions: Vec<Subscription>,
    pub(super) content_scroll: gpui_kit::ScrollHandle,
    settings_window: AnyWindowHandle,
    pub(super) settings_panel_focus: FocusHandle,
    pub(super) settings_content_focus: gpui_kit::FocusHandle,
    pub(super) close_confirmation_focus: LeaveConfirmationFocus,
    pub(super) profile_switch_confirmation_focus: LeaveConfirmationFocus,
    pub(super) profile_reload_confirmation_focus: LeaveConfirmationFocus,
    pub(super) profile_delete_confirmation_focus: LeaveConfirmationFocus,
    pub(super) quit_confirmation_focus: LeaveConfirmationFocus,
    pub(super) sftp_advanced_open: bool,
    pub(super) vault_availability: Option<VaultKeyAvailability>,
    pub(super) vault_loading: bool,
    pub(super) vault_busy: bool,
    pub(super) vault_outcome_unknown: bool,
    pub(super) vault_status: Option<String>,
    pub(super) vault_error: Option<String>,
    pub(super) settings_inputs: SettingsInputs,
    pub(super) profile_inputs: ProfileInputs,
    pub(super) settings_input_errors: BTreeMap<&'static str, String>,
    pub(super) profile_input_errors: BTreeMap<&'static str, String>,
    pub(super) settings_issues: Vec<SettingsIssue>,
    pub(super) profile_issues: Vec<ProfileIssue>,
    pub(super) status: Option<String>,
    pub(super) status_is_error: bool,
    pub(super) settings_success_status: Option<SettingsSuccessStatus>,
    workbench_layout_requests: workbench_layout::WorkbenchLayoutRequests,
    pub(super) loading_settings: bool,
    pub(super) settings_readback_running: bool,
    pub(super) loading_profiles: bool,
    settings_load_generation: u64,
    profiles_load_generation: u64,
    profiles_watch_generation: u64,
    profiles_watch_in_flight: bool,
    profiles_watch_pending: bool,
    pub(super) settings_load_started: bool,
    pub(super) profiles_load_started: bool,
    pub(super) close_confirmation: bool,
    pub(super) quit_confirmation: bool,
    pub(super) profile_switch_confirmation: bool,
    pub(super) profile_reload_confirmation: bool,
    pub(super) profile_delete_confirmation: bool,
    pub(super) pending_profile_selection: Option<Option<String>>,
    pub(super) pending_profile_delete: Option<PendingProfileDelete>,
    pub(super) profile_list_error: Option<String>,
    pub(super) settings_error: Option<String>,
    pub(super) _settings_subscriptions: Vec<Subscription>,
    pub(super) _profile_subscriptions: Vec<Subscription>,
}

pub(crate) struct PreferencesPanelServices {
    pub(crate) preferences: PreferencesService,
    pub(crate) profiles: ProfileService,
    pub(crate) vault_keys: Option<VaultKeyManagementService>,
    pub(crate) configuration_changes: Option<ConfigurationChangeService>,
    pub(crate) configuration_directory: Option<ConfigurationDirectoryService>,
    pub(crate) executor: ApplicationTaskExecutor,
}

impl PreferencesPanel {
    pub(crate) fn new(
        services: PreferencesPanelServices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let PreferencesPanelServices {
            preferences,
            profiles,
            vault_keys,
            configuration_changes,
            configuration_directory,
            executor,
        } = services;
        let keyword_editor = terminal::KeywordEditorState::new(window, cx);
        let color_fields = color_fields::ColorField::all(window, cx);
        let suggestion_selects = terminal::SuggestionSelects::new(window, cx);
        let connectivity = connectivity::ConnectivityState::new(executor.clone(), window, cx);
        let vault_protection = vault_protection::VaultProtectionState::new(window, cx);
        let (settings_inputs, settings_subscriptions) = Self::create_settings_inputs(window, cx);
        Self::configure_settings_number_inputs(&settings_inputs, window, cx);
        let (profile_inputs, profile_subscriptions) = Self::create_profile_inputs(window, cx);
        let interface_language_select =
            cx.new(|cx| SelectState::new(interface_language_options(), None, window, cx));
        let background_opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(100.)
        });
        let window_opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(35.)
                .max(100.)
                .step(1.)
                .default_value(100.)
        });
        let interface_scale_slider = cx.new(|_| {
            SliderState::new()
                .min(f32::from(MIN_INTERFACE_SCALE))
                .max(f32::from(MAX_INTERFACE_SCALE))
                .step(1.)
                .default_value(100.)
        });
        let appearance_control_subscriptions = vec![
            // Applied when the button is released: a slider that changes its own size while it is
            // dragged would run away from the pointer.
            cx.subscribe(
                &interface_scale_slider,
                |panel, _, event: &SliderEvent, cx| match event {
                    SliderEvent::Release(SliderValue::Single(value)) => {
                        let value = value.round() as u16;
                        panel.edit_settings(|settings| settings.interface_scale = value, cx);
                    }
                    _ => cx.notify(),
                },
            ),
            cx.subscribe(
                &interface_language_select,
                |panel, _, event: &SelectEvent<Vec<InterfaceLanguageOption>>, cx| {
                    if let SelectEvent::Confirm(Some(language)) = event {
                        panel.edit_settings(|settings| settings.interface_language = *language, cx);
                    }
                },
            ),
            cx.subscribe(
                &background_opacity_slider,
                |panel, _, event: &SliderEvent, cx| {
                    if let SliderEvent::Change(SliderValue::Single(value)) = event {
                        let value = value.round().clamp(0., 100.) as u8;
                        panel.edit_settings(|settings| settings.background_opacity = value, cx);
                    }
                },
            ),
            cx.subscribe(
                &window_opacity_slider,
                |panel, _, event: &SliderEvent, cx| {
                    if let SliderEvent::Change(SliderValue::Single(value)) = event {
                        let value = value.round().clamp(35., 100.) as u8;
                        panel.edit_settings(|settings| settings.window_opacity = value, cx);
                    }
                },
            ),
        ];
        let navigation_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Search settings"))
        });
        let navigation_search_subscription = cx.subscribe(
            &navigation_search,
            |panel, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().to_string();
                    if panel.navigation_search_query != query {
                        panel.update_navigation_search_query(query, cx);
                    }
                }
            },
        );
        let mut panel = Self {
            screen_color_sampling: color_sampling::ScreenColorSamplingState::default(),
            settings_autosave: autosave::SettingsAutosaveState::default(),
            keyword_editor,
            color_fields,
            updates: None,
            adb: None,
            suggestion_selects,
            connectivity,
            vault_protection,
            desktop_about: desktop_about::DesktopAboutState::default(),
            shortcut_platform: keyboard_platform(),
            shortcut_capture: None,
            shortcut_capture_subscription: None,
            shortcut_field_errors: BTreeMap::new(),
            recovery: preferences.recovery_state(),
            preferences,
            profiles,
            host_management: None,
            vault_keys,
            configuration_changes,
            configuration_directory,
            recovery_directory_status: None,
            configuration_change_cancellation: CancellationToken::new(),
            executor,
            settings: None,
            theme_mode: super::ThemeMode::System,
            profile_rows: Vec::new(),
            profile_draft: None,
            selected_profile_id: None,
            selected_profile_is_default: false,
            profile_operation_running: false,
            profile_scan: profile_scan::ProfileScanState::default(),
            profile_advanced_open: false,
            profile_default_outcome_unknown: false,
            profile_delete_outcome_unknown: false,
            profile_unknown_readback: None,
            section: PreferencesSection::Appearance,
            return_to_host_editor: false,
            navigation_search,
            navigation_search_query: String::new(),
            selected_navigation_target: None,
            pending_navigation_search_scroll: None,
            _navigation_search_subscription: navigation_search_subscription,
            interface_language_select,
            background_opacity_slider,
            window_opacity_slider,
            interface_scale_slider,
            lamp_preview: cx.new(|_| LampPreview::new()),
            _appearance_control_subscriptions: appearance_control_subscriptions,
            content_scroll: gpui_kit::ScrollHandle::new(),
            settings_window: window.window_handle(),
            settings_panel_focus: cx.focus_handle(),
            settings_content_focus: cx.focus_handle(),
            close_confirmation_focus: LeaveConfirmationFocus::new(cx),
            profile_switch_confirmation_focus: LeaveConfirmationFocus::new(cx),
            profile_reload_confirmation_focus: LeaveConfirmationFocus::new(cx),
            profile_delete_confirmation_focus: LeaveConfirmationFocus::new(cx),
            quit_confirmation_focus: LeaveConfirmationFocus::new(cx),
            sftp_advanced_open: false,
            vault_availability: None,
            vault_loading: false,
            vault_busy: false,
            vault_outcome_unknown: false,
            vault_status: None,
            vault_error: None,
            settings_inputs,
            profile_inputs,
            settings_input_errors: BTreeMap::new(),
            profile_input_errors: BTreeMap::new(),
            settings_issues: Vec::new(),
            profile_issues: Vec::new(),
            status: None,
            status_is_error: false,
            settings_success_status: None,
            workbench_layout_requests: workbench_layout::WorkbenchLayoutRequests::default(),
            loading_settings: false,
            settings_readback_running: false,
            loading_profiles: false,
            settings_load_generation: 0,
            profiles_load_generation: 0,
            profiles_watch_generation: 0,
            profiles_watch_in_flight: false,
            profiles_watch_pending: false,
            settings_load_started: false,
            profiles_load_started: false,
            close_confirmation: false,
            quit_confirmation: false,
            profile_switch_confirmation: false,
            profile_reload_confirmation: false,
            profile_delete_confirmation: false,
            pending_profile_selection: None,
            pending_profile_delete: None,
            profile_list_error: None,
            settings_error: None,
            _settings_subscriptions: settings_subscriptions,
            _profile_subscriptions: profile_subscriptions,
        };
        panel.ensure_loaded(window, cx);
        panel.load_integrations(cx);
        panel.watch_configuration_changes(cx);
        panel
    }

    pub(crate) fn with_updates(mut self, updates: Entity<crate::features::updates::Updates>, cx: &mut Context<Self>) -> Self {
        cx.observe(&updates, |_, _, cx| cx.notify()).detach();
        self.updates = Some(updates);
        self
    }

    pub fn with_host_management_service(mut self, service: HostManagementService) -> Self {
        self.host_management = Some(service);
        self
    }

    pub fn begin_local_profile_editor(
        &mut self,
        _group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_section(PreferencesSection::Profiles, cx);
        self.request_profile_selection(None, window, cx);
        self.selected_navigation_target = None;
        cx.notify();
    }

    pub(super) fn ensure_loaded(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_load_started {
            self.settings_load_started = true;
            self.spawn_settings_load(cx);
        }
        if !self.profiles_load_started {
            self.profiles_load_started = true;
            self.spawn_profile_load(cx);
        }
    }

    pub fn set_theme_mode(&mut self, mode: super::ThemeMode, cx: &mut Context<Self>) {
        if self.theme_mode != mode {
            self.theme_mode = mode;
            cx.notify();
        }
    }

    pub(crate) fn update_navigation_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.navigation_search_query != query {
            self.navigation_search_query = query;
            cx.notify();
        }
    }

    pub(super) fn reconcile_navigation_search_selection(
        &mut self,
    ) -> super::render::NavigationSearchSelection {
        super::render::resolve_navigation_search_selection(
            &self.navigation_search_query,
            self.section,
            self.selected_navigation_target.as_deref(),
            self.settings.as_ref().map(|draft| draft.value()),
        )
    }

    pub fn select_keybindings(&mut self, cx: &mut Context<Self>) {
        self.select_section(PreferencesSection::Shortcuts, cx);
    }

    pub(crate) fn focus_initial_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let confirmation = if self.quit_confirmation {
            Some(&self.quit_confirmation_focus)
        } else if self.profile_delete_confirmation {
            Some(&self.profile_delete_confirmation_focus)
        } else if self.profile_reload_confirmation {
            Some(&self.profile_reload_confirmation_focus)
        } else if self.profile_switch_confirmation {
            Some(&self.profile_switch_confirmation_focus)
        } else if self.close_confirmation {
            Some(&self.close_confirmation_focus)
        } else {
            None
        };
        if let Some(focus) = confirmation {
            if !focus.container.contains_focused(window, cx) {
                window.focus(&focus.keep_editing, cx);
            }
        } else {
            window.focus(&self.settings_content_focus, cx);
        }
    }

    pub(crate) fn has_leave_confirmation(&self) -> bool {
        self.close_confirmation
            || self.profile_switch_confirmation
            || self.profile_reload_confirmation
            || self.profile_delete_confirmation
            || self.quit_confirmation
    }

    pub(super) fn schedule_leave_confirmation_focus(
        &mut self,
        confirmation: LeaveConfirmation,
        cx: &mut Context<Self>,
    ) {
        let focus = match confirmation {
            LeaveConfirmation::Close => &mut self.close_confirmation_focus,
            LeaveConfirmation::ProfileSwitch => &mut self.profile_switch_confirmation_focus,
            LeaveConfirmation::ProfileReload => &mut self.profile_reload_confirmation_focus,
            LeaveConfirmation::ProfileDelete => &mut self.profile_delete_confirmation_focus,
            LeaveConfirmation::Quit => &mut self.quit_confirmation_focus,
        };
        focus.generation = focus.generation.wrapping_add(1);
        let generation = focus.generation;
        cx.emit(PreferencesEvent::LeaveConfirmationChanged);
        let owner = cx.weak_entity();
        let window_handle = self.settings_window;
        cx.defer(move |app| {
            let _ = window_handle.update(app, |_, window, app| {
                let _ = owner.update(app, |panel, cx| {
                    if !panel.is_current_leave_confirmation(confirmation, generation) {
                        return;
                    }
                    let return_focus = window
                        .focused(cx)
                        .filter(|focus| panel.settings_panel_focus.contains(focus, window));
                    let focus = match confirmation {
                        LeaveConfirmation::Close => &mut panel.close_confirmation_focus,
                        LeaveConfirmation::ProfileSwitch => {
                            &mut panel.profile_switch_confirmation_focus
                        }
                        LeaveConfirmation::ProfileReload => {
                            &mut panel.profile_reload_confirmation_focus
                        }
                        LeaveConfirmation::ProfileDelete => {
                            &mut panel.profile_delete_confirmation_focus
                        }
                        LeaveConfirmation::Quit => &mut panel.quit_confirmation_focus,
                    };
                    if !focus.container.contains_focused(window, cx) {
                        focus.return_focus = return_focus;
                    }
                    cx.on_next_frame(window, move |panel, window, cx| {
                        if panel.is_current_leave_confirmation(confirmation, generation) {
                            panel.focus_initial_control(window, cx);
                        }
                    });
                });
            });
        });
    }

    fn is_current_leave_confirmation(
        &self,
        confirmation: LeaveConfirmation,
        generation: u64,
    ) -> bool {
        match confirmation {
            LeaveConfirmation::Close => {
                self.close_confirmation
                    && !self.quit_confirmation
                    && !self.profile_switch_confirmation
                    && !self.profile_reload_confirmation
                    && !self.profile_delete_confirmation
                    && self.close_confirmation_focus.generation == generation
            }
            LeaveConfirmation::ProfileSwitch => {
                self.profile_switch_confirmation
                    && !self.quit_confirmation
                    && !self.profile_reload_confirmation
                    && !self.profile_delete_confirmation
                    && self.profile_switch_confirmation_focus.generation == generation
            }
            LeaveConfirmation::ProfileReload => {
                self.profile_reload_confirmation
                    && !self.quit_confirmation
                    && !self.profile_delete_confirmation
                    && self.profile_reload_confirmation_focus.generation == generation
            }
            LeaveConfirmation::ProfileDelete => {
                self.profile_delete_confirmation
                    && !self.quit_confirmation
                    && self.profile_delete_confirmation_focus.generation == generation
            }
            LeaveConfirmation::Quit => {
                self.quit_confirmation && self.quit_confirmation_focus.generation == generation
            }
        }
    }

    pub(super) fn restore_leave_confirmation_focus(
        &mut self,
        confirmation: LeaveConfirmation,
        cx: &mut Context<Self>,
    ) {
        let focus = match confirmation {
            LeaveConfirmation::Close => &mut self.close_confirmation_focus,
            LeaveConfirmation::ProfileSwitch => &mut self.profile_switch_confirmation_focus,
            LeaveConfirmation::ProfileReload => &mut self.profile_reload_confirmation_focus,
            LeaveConfirmation::ProfileDelete => &mut self.profile_delete_confirmation_focus,
            LeaveConfirmation::Quit => &mut self.quit_confirmation_focus,
        };
        focus.generation = focus.generation.wrapping_add(1);
        let container = focus.container.clone();
        let return_focus = focus.return_focus.take();
        cx.emit(PreferencesEvent::LeaveConfirmationChanged);
        let window_handle = self.settings_window;
        let owner = cx.weak_entity();
        cx.defer(move |app| {
            let _ = window_handle.update(app, |_, window, app| {
                let _ = owner.update(app, |panel, cx| {
                    if !container.contains_focused(window, cx) {
                        return;
                    }
                    if panel.has_leave_confirmation() {
                        panel.focus_initial_control(window, cx);
                    } else if let Some(focus) = return_focus
                        .filter(|focus| panel.settings_panel_focus.contains(focus, window))
                    {
                        window.focus(&focus, cx);
                    } else {
                        window.focus(&panel.settings_content_focus, cx);
                    }
                });
            });
        });
    }

    pub fn focus_navigation_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_leave_confirmation() {
            self.focus_initial_control(window, cx);
            return;
        }
        let focus = self.navigation_search.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    pub(crate) fn begin_modal_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_shortcut_capture(cx);
        self.section = PreferencesSection::Appearance;
        self.navigation_search_query.clear();
        self.selected_navigation_target = None;
        self.pending_navigation_search_scroll = None;
        self.profile_advanced_open = false;
        set_input(&self.navigation_search, String::new(), window, cx);
        self.reset_page_disclosures();
        self.content_scroll = gpui_kit::ScrollHandle::new();
        self.recover_pending_settings_on_open(cx);
        self.refresh_integrations_on_modal_open(cx);
        cx.notify();
    }

    pub(super) fn reset_page_disclosures(&mut self) {
        self.screen_color_sampling.cancel();
        self.sftp_advanced_open = false;
        self.desktop_about.advanced_expanded = false;
        self.connectivity.key_visible = false;
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigation_search.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Search settings"), window, cx);
        });
        self.refresh_locale_placeholders(window, cx);
        cx.notify();
    }

    pub fn handle_escape(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.screen_color_sampling.cancel() {
            cx.notify();
            return;
        }
        if self.quit_confirmation {
            self.cancel_quit(cx);
            return;
        }
        if self.profile_delete_confirmation {
            self.cancel_delete_profile(cx);
            return;
        }
        if self.profile_reload_confirmation {
            self.cancel_profile_reload(cx);
            return;
        }
        if self.profile_switch_confirmation {
            self.cancel_profile_switch(cx);
            return;
        }
        if self.close_confirmation {
            self.cancel_close(cx);
            return;
        }
        self.request_close(cx);
    }

    pub(super) fn clear_transient_status(&mut self) {
        let saving = self
            .settings
            .as_ref()
            .is_some_and(|draft| draft.status() == super::DraftStatus::Saving);
        if !saving {
            self.status = None;
            self.status_is_error = false;
            self.settings_success_status = None;
        }
    }

    pub(super) fn select_section(&mut self, section: PreferencesSection, cx: &mut Context<Self>) {
        if self.section == section && self.selected_navigation_target.is_none() {
            return;
        }
        if section != PreferencesSection::Shortcuts {
            self.cancel_shortcut_capture(cx);
        }
        if self.section != section {
            self.reset_page_disclosures();
            self.clear_transient_status();
            self.pending_navigation_search_scroll = None;
            self.content_scroll = gpui_kit::ScrollHandle::new();
        }
        self.section = section;
        self.selected_navigation_target = None;
        cx.notify();
    }

    pub(crate) fn show_profiles(&mut self, cx: &mut Context<Self>) {
        self.select_section(PreferencesSection::Profiles, cx);
    }

    pub fn show_toolbar(&mut self, cx: &mut Context<Self>) {
        self.select_section(PreferencesSection::Toolbar, cx);
    }

    pub fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.navigation_search_query.is_empty() {
            self.navigation_search_query.clear();
            set_input(&self.navigation_search, String::new(), window, cx);
        }
        self.select_section(PreferencesSection::About, cx);
        self.focus_initial_control(window, cx);
    }

    pub fn set_return_to_host_editor(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.return_to_host_editor != visible {
            self.return_to_host_editor = visible;
            cx.notify();
        }
    }

    pub fn settings_snapshot(&self) -> Option<SettingsSnapshot> {
        self.settings.as_ref().map(|draft| draft.value().clone())
    }

    pub fn terminal_color_scheme(&self) -> Option<TerminalColorScheme> {
        self.settings
            .as_ref()
            .map(|draft| draft.value().terminal.color_scheme)
    }

    fn spawn_settings_load(&mut self, cx: &mut Context<Self>) {
        let generation = self.begin_settings_load();
        let service = self.preferences.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(|_| async move { service.load_settings().await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_settings_load(result, generation, window, cx)
            });
        })
        .detach();
    }

    fn spawn_profile_load(&mut self, cx: &mut Context<Self>) {
        let generation = self.begin_profile_load();
        let service = self.profiles.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(|_| async move { service.list_profiles().await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_profile_load(result, generation, window, cx)
            });
        })
        .detach();
    }

    fn begin_settings_load(&mut self) -> u64 {
        self.settings_load_generation = self.settings_load_generation.wrapping_add(1).max(1);
        self.loading_settings = true;
        self.settings_load_generation
    }

    fn begin_profile_load(&mut self) -> u64 {
        self.profiles_watch_pending |= self.profiles_watch_in_flight;
        self.profiles_watch_in_flight = false;
        self.profiles_watch_generation = self.profiles_watch_generation.wrapping_add(1).max(1);
        self.profiles_load_generation = self.profiles_load_generation.wrapping_add(1).max(1);
        self.loading_profiles = true;
        self.profiles_load_generation
    }

    fn finish_settings_load(
        &mut self,
        result: Result<VersionedSettings, AppError>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.settings_load_generation {
            return;
        }
        let reloading = self.settings.is_some();
        self.loading_settings = false;
        self.settings_readback_running = false;
        match result {
            Ok(mut versioned) => {
                Self::resolve_legacy_terminal_theme(&mut versioned.settings, window, cx);
                let previous_theme_mode = self.theme_mode;
                let loaded_theme_mode = versioned.settings.theme_mode;
                let loaded_settings = versioned.settings.clone();
                self.install_settings(versioned, window, cx);
                self.settings_error = None;
                self.status = None;
                self.settings_success_status = reloading.then_some(SettingsSuccessStatus::Reloaded);
                if previous_theme_mode != loaded_theme_mode {
                    self.set_theme_mode(loaded_theme_mode, cx);
                }
                cx.emit(PreferencesEvent::SettingsLoaded(loaded_settings));
                self.flush_pending_workbench_layout(cx);
            }
            Err(error) => {
                self.settings_error = Some(localized_error(&error));
                self.status = None;
                self.settings_success_status = None;
            }
        }
        cx.notify();
    }

    fn install_settings(
        &mut self,
        mut versioned: VersionedSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::resolve_legacy_terminal_theme(&mut versioned.settings, window, cx);
        let snapshot = DraftSnapshot {
            value: versioned.settings,
            revision: versioned.revision,
        };
        self.settings_autosave.reset();
        self.clear_keyword_preset_state();
        self.sync_settings_inputs(&snapshot.value, window, cx);
        self.theme_mode = snapshot.value.theme_mode;
        self.settings_input_errors.clear();
        self.shortcut_field_errors.clear();
        self.reconcile_keyword_editor(
            &snapshot.value.terminal.keyword_highlights.rules,
            window,
            cx,
        );
        self.settings = Some(ConfigDraft::new(snapshot));
        self.refresh_settings_issues();
    }

    fn resolve_legacy_terminal_theme(
        settings: &mut SettingsSnapshot,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        super::legacy_terminal_theme::resolve_legacy_terminal_theme(
            settings,
            window.appearance(),
            cx,
        );
    }

    fn finish_profile_load(
        &mut self,
        result: Result<Vec<VersionedProfile>, AppError>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.profiles_load_generation {
            return;
        }
        self.loading_profiles = false;
        match result {
            Ok(rows) => {
                self.profile_list_error = None;
                if self.profile_scan.requires_readback {
                    self.profile_scan.requires_readback = false;
                    cx.emit(PreferencesEvent::ProfilesChanged);
                    self.status = Some(
                        crate::locale::text(
                            "The current profile list was read. The scan write was not retried.",
                        )
                        .to_string(),
                    );
                } else if self.profile_default_outcome_unknown {
                    if rows.iter().filter(|row| row.profile.is_default).count() > 1 {
                        self.profile_rows = rows;
                        self.profile_list_error = Some(crate::locale::text(
                            "The readback contains multiple default profiles. Repair the configuration and reload.",
                        ).to_string());
                        self.resume_deferred_profile_revision_check(cx);
                        cx.notify();
                        return;
                    }
                    self.profile_default_outcome_unknown = false;
                    cx.emit(PreferencesEvent::ProfilesChanged);
                    self.status = Some(crate::locale::text(
                        "The current default was verified; the original operation was not retried.",
                    ).to_string());
                } else if self.profile_delete_outcome_unknown {
                    self.profile_delete_outcome_unknown = false;
                    cx.emit(PreferencesEvent::ProfilesChanged);
                    self.status = Some(
                        crate::locale::text(
                            "The profile list was verified; the original delete was not retried.",
                        )
                        .to_string(),
                    );
                } else if let Some(submitted) = self.profile_draft.as_ref().and_then(|draft| {
                    (draft.status() == super::DraftStatus::OutcomeUnknown)
                        .then(|| draft.pending_save_value().cloned())
                        .flatten()
                }) {
                    let readback = submitted
                        .id
                        .as_deref()
                        .and_then(|id| rows.iter().find(|row| row.profile.id == id).cloned());
                    if readback
                        .as_ref()
                        .is_some_and(|row| profile_to_draft(row.profile.clone()) == submitted)
                    {
                        self.selected_profile_id = submitted.id;
                        cx.emit(PreferencesEvent::ProfilesChanged);
                        self.profile_unknown_readback = None;
                        self.status =
                            Some(crate::locale::text("The profile save was verified.").to_string());
                    } else {
                        self.profile_rows = rows;
                        self.profile_unknown_readback = Some(readback);
                        self.profile_list_error = Some(crate::locale::text(
                            "The readback differs from the submitted profile. Use the current version or keep the draft.",
                        ).to_string());
                        self.resume_deferred_profile_revision_check(cx);
                        cx.notify();
                        return;
                    }
                }
                let requested = self.selected_profile_id.clone();
                let selected = requested
                    .as_deref()
                    .and_then(|id| rows.iter().find(|row| row.profile.id == id))
                    .or_else(|| rows.iter().find(|row| row.profile.is_default))
                    .or_else(|| rows.first())
                    .cloned();
                self.profile_rows = rows;
                if let Some(profile) = selected {
                    self.install_profile(profile, window, cx);
                } else {
                    self.selected_profile_id = None;
                    self.profile_draft = None;
                    self.selected_profile_is_default = false;
                }
            }
            Err(error) => self.profile_list_error = Some(localized_error(&error)),
        }
        self.resume_deferred_profile_revision_check(cx);
        cx.notify();
    }

    fn install_profile(
        &mut self,
        versioned: VersionedProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = versioned.profile.id.clone();
        let is_default = versioned.profile.is_default;
        let revision = versioned.revision;
        let draft = profile_to_draft(versioned.profile);
        self.selected_profile_id = Some(id);
        self.selected_profile_is_default = is_default;
        self.reset_profile_form(draft, Some(revision), is_default, window, cx);
    }

    fn sync_settings_inputs(
        &self,
        settings: &SettingsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interface_language_select.update(cx, |select, cx| {
            select.set_selected_value(&settings.interface_language, window, cx);
        });
        for (slider, percentage, minimum) in [
            (
                &self.background_opacity_slider,
                settings.background_opacity,
                0.,
            ),
            (&self.window_opacity_slider, settings.window_opacity, 35.),
        ] {
            let next = f32::from(percentage).clamp(minimum, 100.);
            if slider.read(cx).value().end().round() != next {
                slider.update(cx, |state, cx| state.set_value(next, window, cx));
            }
        }
        let scale = f32::from(settings.interface_scale);
        if self.interface_scale_slider.read(cx).value().end() != scale {
            self.interface_scale_slider
                .update(cx, |state, cx| state.set_value(scale, window, cx));
        }
        self.suggestion_selects
            .sync_from_settings(settings, window, cx);
        set_input(
            &self.settings_inputs.font_family,
            settings.terminal.font_family.clone(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.font_fallbacks,
            settings.terminal.font_fallbacks.join(", "),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.minimum_contrast,
            settings.terminal.minimum_contrast.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.background_command_notify_seconds,
            settings
                .terminal
                .background_command_notify_seconds
                .to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.font_size,
            settings.terminal.font_size.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.line_height,
            settings.terminal.line_height.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.scrollback,
            settings.terminal.scrollback.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.background_path,
            settings.background_image_path.clone(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.background_opacity,
            settings.background_opacity.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.window_opacity,
            settings.window_opacity.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.sftp_global_transfers,
            settings.sftp.global_transfers.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.sftp_host_transfers,
            settings.sftp.host_transfers.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.sftp_pipeline_depth,
            settings.sftp.pipeline_depth.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.sftp_packet_bytes,
            (f64::from(settings.sftp.packet_bytes) / 1_048_576.).to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.sftp_idle_timeout,
            settings.sftp.idle_timeout_seconds.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.serial_lamp_blink,
            settings.serial_ports.lamp_blink.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.android_lamp_blink,
            settings.android.lamp_blink.to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.adb_path,
            settings.android.adb_path.clone(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.serial_group_name,
            settings.serial_ports.group_name.clone(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.android_group_name,
            settings.android.group_name.clone(),
            window,
            cx,
        );
        for (select, icon) in [
            (&self.settings_inputs.serial_group_icon, &settings.serial_ports.group_icon),
            (&self.settings_inputs.android_group_icon, &settings.android.group_icon),
            (&self.settings_inputs.open_tab_icon, &settings.terminal.open_tab_icon),
        ] {
            let icon = Some(icon.clone()).filter(|icon| !icon.is_empty());
            select.update(cx, |select, cx| {
                if select.selected_value() != Some(&icon) {
                    select.set_selected_value(&icon, window, cx);
                }
            });
        }
        self.sync_color_fields(settings, window, cx);
        set_input(
            &self.settings_inputs.notification_min_duration,
            (f64::from(settings.desktop_notifications.min_duration_ms) / 1000.).to_string(),
            window,
            cx,
        );
        set_input(
            &self.settings_inputs.notification_throttle,
            (f64::from(settings.desktop_notifications.throttle_ms) / 1000.).to_string(),
            window,
            cx,
        );
    }

    fn sync_profile_inputs(
        &self,
        draft: &ProfileDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        set_input(&self.profile_inputs.name, draft.name.clone(), window, cx);
        set_input(&self.profile_inputs.shell, draft.shell.clone(), window, cx);
        set_input(
            &self.profile_inputs.working_directory,
            draft.cwd.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_textarea(
            &self.profile_inputs.arguments,
            draft.args.join("\n"),
            window,
            cx,
        );
        set_textarea(
            &self.profile_inputs.environment,
            format_environment(&draft.env),
            window,
            cx,
        );
    }

    fn reset_profile_form(
        &mut self,
        value: ProfileDraft,
        revision: Option<ConfigRevision>,
        is_default: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_profile_inputs(&value, window, cx);
        self.profile_draft = Some(ConfigDraft::new(DraftSnapshot { value, revision }));
        self.selected_profile_is_default = is_default;
        self.profile_input_errors.clear();
        self.profile_issues.clear();
    }
}

impl EventEmitter<PreferencesEvent> for PreferencesPanel {}

pub(super) fn parse_environment(source: &str) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    for (index, raw_line) in source.lines().enumerate() {
        if raw_line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = raw_line.split_once('=') else {
            return Err(crate::locale::text(format!(
                "Line {} must use KEY=VALUE format.",
                index + 1
            ))
            .to_string());
        };
        if key.trim().is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0')
        {
            return Err(crate::locale::text(format!(
                "Line {} contains an invalid environment variable name or unsupported character.",
                index + 1
            ))
            .to_string());
        }
        if values
            .insert(key.trim().to_owned(), value.to_owned())
            .is_some()
        {
            return Err(crate::locale::text(format!(
                "Line {} defines the same environment variable more than once.",
                index + 1
            ))
            .to_string());
        }
    }
    Ok(values)
}

pub(super) fn recovery_issue_label(kind: ConfigurationIssueKind) -> gpui_kit::SharedString {
    match kind {
        ConfigurationIssueKind::MalformedToml => crate::locale::text("Invalid TOML"),
        ConfigurationIssueKind::UnsupportedSchema => {
            crate::locale::text("Unsupported configuration version")
        }
        ConfigurationIssueKind::Unreadable => crate::locale::text("File could not be read"),
    }
}

fn format_environment(environment: &BTreeMap<String, String>) -> String {
    environment
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn profile_to_draft(profile: TerminalProfile) -> ProfileDraft {
    ProfileDraft {
        icon: None,
        id: Some(profile.id),
        name: profile.name,
        shell: profile.shell,
        args: profile.args,
        cwd: profile.cwd,
        env: profile.env,
        sidebar_group_id: profile.sidebar_group_id,
        sort_order: profile.sort_order,
    }
}
