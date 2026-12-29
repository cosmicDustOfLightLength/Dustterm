//! Terminal templates and saved local hosts; the form stores only what the user confirmed.

use std::collections::BTreeMap;

use gpui_kit::{
    AppContext as _, Context, Entity, Focusable, ScrollHandle, SharedString, Subscription, Window,
    component::{
        input::{InputEvent, InputState, TextareaState},
        searchable_list::SearchableListItem,
        select::{SelectEvent, SelectState},
    },
};
use dustterm_application::{
    AppError, ProfileService, PublicErrorCode,
    connections::management::{
        CredentialCleanupStatus, HostDeletionReceipt, LocalHostDraft, LocalHostSaveRecoveryToken,
        ManagedLocalHost, RecoverableLocalHostSaveOutcome,
    },
    local_shells::LocalShellCandidate,
    preferences::{ProfileDraft, VersionedProfile},
};
use dustterm_domain::{
    identity::HostId,
    preferences::{ConfigRevision, ConfigurationMode, TerminalProfile},
    sessions::LocalSessionTarget,
};
use tokio_util::sync::CancellationToken;

use super::host_icon_select::{HostIconSelect, HostIconSelectEvent, icon_select};
use super::{
    editor_text::{ListSeparator, format_list, parse_list},
    form::create_input,
    panel::{
        ConnectionsEditorKind, ConnectionsEvent, ConnectionsPanel, HostFilePickerTarget,
        SavedSelectionTarget, saved_selection_event,
    },
};

pub(super) fn local_host_projection(
    host: ManagedLocalHost,
    env: BTreeMap<String, String>,
) -> VersionedProfile {
    VersionedProfile {
        profile: TerminalProfile {
            icon: host.icon,
            id: host.id.as_str().to_owned(),
            name: host.name,
            shell: host.shell,
            args: host.args,
            cwd: host.cwd,
            env,
            is_default: false,
            sidebar_group_id: host.group_id,
            sort_order: host.sort_order,
            created_at: host.created_at,
            updated_at: host.updated_at,
        },
        revision: host.revision,
    }
}

fn local_shell_candidate_fields(
    candidate: &LocalShellCandidate,
) -> Result<(String, String), String> {
    let shell = candidate
        .program()
        .to_os_string()
        .into_string()
        .map_err(|_| {
            crate::locale::text(
                "This Shell path cannot be represented as text. Enter the path manually.",
            )
            .to_string()
        })?;
    if shell.contains('\0') || shell.contains('\r') || shell.contains('\n') {
        return Err(crate::locale::text(
            "This Shell path cannot be represented in a single line. Enter the path manually.",
        )
        .to_string());
    }
    let mut arguments = Vec::with_capacity(candidate.args().len());
    for argument in candidate.args() {
        let argument = argument.to_os_string().into_string().map_err(|_| {
            crate::locale::text(
                "These Shell arguments cannot be represented without loss. Enter them manually.",
            )
            .to_string()
        })?;
        if argument.contains('\0') {
            return Err(crate::locale::text(
                "These Shell arguments contain a null character. Enter them manually.",
            )
            .to_string());
        }
        arguments.push(argument);
    }
    Ok((shell, format_list(&arguments, ListSeparator::Lines)))
}

pub(super) fn local_shell_candidate_matches(
    candidate: &LocalShellCandidate,
    program: &str,
    args: &str,
) -> bool {
    let Ok(arguments) = parse_profile_arguments(args) else {
        return false;
    };
    candidate.program() == std::ffi::OsStr::new(program)
        && candidate
            .args()
            .iter()
            .map(|arg| arg.as_os_str())
            .eq(arguments.iter().map(std::ffi::OsStr::new))
}

fn local_host_id(value: &str) -> Result<HostId, AppError> {
    HostId::parse(value).map_err(|_| AppError::invalid("The local host identifier is invalid"))
}

fn local_host_draft(value: ProfileDraft) -> Result<LocalHostDraft, AppError> {
    Ok(LocalHostDraft {
        icon: value.icon,
        id: value.id.as_deref().map(local_host_id).transpose()?,
        group_id: value.sidebar_group_id,
        name: value.name,
        shell: value.shell,
        args: value.args,
        cwd: value.cwd,
        env: value.env,
        sort_order: value.sort_order,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LocalHostEditorMode {
    Create,
    Edit,
    Duplicate,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum LocalHostEditorSection {
    #[default]
    Properties,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LocalHostValidationField {
    Name,
    Group,
    Shell,
    WorkingDirectory,
    Arguments,
    Environment,
}

impl LocalHostValidationField {
    fn section(self) -> LocalHostEditorSection {
        match self {
            Self::Name | Self::Group | Self::Shell | Self::WorkingDirectory => {
                LocalHostEditorSection::Properties
            }
            Self::Arguments | Self::Environment => LocalHostEditorSection::Terminal,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct LocalHostEditorLoadIntent {
    pub(super) profile_id: String,
    pub(super) mode: LocalHostEditorMode,
    pub(super) generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum LocalHostPendingAction {
    Create(Option<String>),
    Edit(String),
    Duplicate(String),
    Select(Option<String>),
    Delete(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum LocalHostUnknownMutation {
    Save {
        profile_id: String,
    },
    Delete {
        profile_id: String,
        revision: ConfigRevision,
    },
}

#[derive(Clone)]
pub(super) struct LocalHostGroupOption {
    pub(super) id: Option<String>,
    name: LocalHostGroupName,
}

#[derive(Clone)]
enum LocalHostGroupName {
    Ungrouped,
    Missing(String),
    Named(SharedString),
}

impl SearchableListItem for LocalHostGroupOption {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        match &self.name {
            LocalHostGroupName::Ungrouped => crate::locale::text("Ungrouped"),
            LocalHostGroupName::Missing(id) => crate::locale::text(format!("Missing group ({id})")),
            LocalHostGroupName::Named(name) => name.clone(),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

fn local_host_group_options(
    groups: &[dustterm_application::connections::management::HostGroup],
    selected: Option<&str>,
) -> Vec<LocalHostGroupOption> {
    let mut options = Vec::with_capacity(groups.len() + 2);
    options.push(LocalHostGroupOption {
        id: None,
        name: LocalHostGroupName::Ungrouped,
    });
    options.extend(groups.iter().map(|group| LocalHostGroupOption {
        id: Some(group.id.clone()),
        name: LocalHostGroupName::Named(SharedString::from(group.name.clone())),
    }));
    if let Some(id) = selected.filter(|id| !groups.iter().any(|group| group.id == *id)) {
        options.push(LocalHostGroupOption {
            id: Some(id.to_owned()),
            name: LocalHostGroupName::Missing(id.to_owned()),
        });
    }
    options
}

pub(super) struct LocalHostEditor {
    pub(super) profile_id: String,
    pub(super) mode: LocalHostEditorMode,
    pub(super) section: LocalHostEditorSection,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) revision: Option<ConfigRevision>,
    pub(super) name: Entity<InputState>,
    pub(super) group_select: Entity<SelectState<Vec<LocalHostGroupOption>>>,
    pub(super) shell: Entity<InputState>,
    pub(super) cwd: Entity<InputState>,
    pub(super) args: Entity<TextareaState>,
    pub(super) env: Entity<TextareaState>,
    pub(super) group_id: Option<String>,
    pub(super) icon: Option<String>,
    pub(super) icon_select: Entity<HostIconSelect>,
    pub(super) dirty: bool,
    pub(super) validation_issue: Option<String>,
    validation_field: Option<LocalHostValidationField>,
    pub(super) external_conflict: bool,
    baseline: LocalHostInputBaseline,
    sort_order: i64,
    _group_subscription: Subscription,
    _icon_subscription: Subscription,
    _input_subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LocalHostInputBaseline {
    name: String,
    shell: String,
    cwd: String,
    args: String,
    env: String,
    group_id: Option<String>,
    icon: Option<String>,
}

pub(super) struct LocalHostDefaultRequest {
    profile_id: Option<String>,
    explicit_override: Option<LocalHostInputBaseline>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LocalHostDefaultValues {
    shell: String,
    cwd: String,
    args: String,
    env: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LocalHostDefaultProjection {
    shell: Option<String>,
    cwd: Option<String>,
    args: Option<String>,
    env: Option<String>,
    baseline: LocalHostInputBaseline,
}

fn project_untouched_local_defaults(
    baseline: &LocalHostInputBaseline,
    current: &LocalHostInputBaseline,
    defaults: LocalHostDefaultValues,
) -> LocalHostDefaultProjection {
    let mut next_baseline = baseline.clone();
    let command_untouched = current.shell == baseline.shell && current.args == baseline.args;
    let shell = command_untouched.then_some(defaults.shell);
    let cwd = (current.cwd == baseline.cwd).then_some(defaults.cwd);
    let args = command_untouched.then_some(defaults.args);
    let env = (current.env == baseline.env).then_some(defaults.env);
    if let Some(value) = &shell {
        next_baseline.shell = value.clone();
    }
    if let Some(value) = &cwd {
        next_baseline.cwd = value.clone();
    }
    if let Some(value) = &args {
        next_baseline.args = value.clone();
    }
    if let Some(value) = &env {
        next_baseline.env = value.clone();
    }
    LocalHostDefaultProjection {
        shell,
        cwd,
        args,
        env,
        baseline: next_baseline,
    }
}

fn project_explicit_local_defaults(
    expected: &LocalHostInputBaseline,
    current: &LocalHostInputBaseline,
    defaults: LocalHostDefaultValues,
    baseline: &LocalHostInputBaseline,
) -> LocalHostDefaultProjection {
    let command_untouched = current.shell == expected.shell && current.args == expected.args;
    LocalHostDefaultProjection {
        shell: command_untouched.then_some(defaults.shell),
        cwd: (current.cwd == expected.cwd).then_some(defaults.cwd),
        args: command_untouched.then_some(defaults.args),
        env: (current.env == expected.env).then_some(defaults.env),
        baseline: baseline.clone(),
    }
}

impl LocalHostEditor {
    fn is_dirty(&self, cx: &gpui_kit::App) -> bool {
        self.name.read(cx).value().as_ref() != self.baseline.name
            || self.shell.read(cx).value().as_ref() != self.baseline.shell
            || self.cwd.read(cx).value().as_ref() != self.baseline.cwd
            || self.args.read(cx).value().as_ref() != self.baseline.args
            || self.env.read(cx).value().as_ref() != self.baseline.env
            || self.group_id != self.baseline.group_id
            || self.icon != self.baseline.icon
    }

    fn needs_save(&self, cx: &gpui_kit::App) -> bool {
        local_host_needs_save(self.revision.as_ref(), self.is_dirty(cx))
    }

    fn draft(
        &self,
        cx: &Context<ConnectionsPanel>,
    ) -> Result<ProfileDraft, (LocalHostValidationField, String)> {
        let args_text = self.args.read(cx).value().to_string();
        let env_text = self.env.read(cx).value().to_string();
        Ok(ProfileDraft {
            icon: self.icon.clone(),
            id: Some(self.profile_id.clone()),
            name: self.name.read(cx).value().to_string(),
            shell: self.shell.read(cx).value().to_string(),
            args: parse_profile_arguments(&args_text)
                .map_err(|message| (LocalHostValidationField::Arguments, message))?,
            cwd: optional_path(self.cwd.read(cx).value().as_ref()),
            env: parse_profile_environment(&env_text)
                .map_err(|message| (LocalHostValidationField::Environment, message))?,
            sidebar_group_id: self.group_id.clone(),
            sort_order: self.sort_order,
        })
    }
}

fn local_host_focus_handle(
    editor: &LocalHostEditor,
    field: LocalHostValidationField,
    cx: &gpui_kit::App,
) -> gpui_kit::FocusHandle {
    match field {
        LocalHostValidationField::Name => editor.name.read(cx).focus_handle(cx),
        LocalHostValidationField::Group => editor.group_select.read(cx).focus_handle(cx),
        LocalHostValidationField::Shell => editor.shell.read(cx).focus_handle(cx),
        LocalHostValidationField::WorkingDirectory => editor.cwd.read(cx).focus_handle(cx),
        LocalHostValidationField::Arguments => editor.args.read(cx).focus_handle(cx),
        LocalHostValidationField::Environment => editor.env.read(cx).focus_handle(cx),
    }
}

fn local_host_needs_save(revision: Option<&ConfigRevision>, raw_dirty: bool) -> bool {
    revision.is_none() || raw_dirty
}

pub(super) fn local_host_validation_field(
    message: &str,
    arguments_text: &str,
    working_directory: &str,
) -> Option<LocalHostValidationField> {
    match message {
        "The profile name is empty or too long" | "The local host name is empty or too long" => {
            Some(LocalHostValidationField::Name)
        }
        "The profile shell path is empty or too long" | "The local host shell path is empty or too long" => {
            Some(LocalHostValidationField::Shell)
        }
        "The local host environment variables exceed the limit" => Some(LocalHostValidationField::Environment),
        "Profile arguments or environment variables exceed the limit" | "The local host arguments or working directory exceed the limit" =>
        {
            if working_directory.len() > 4096 || working_directory.contains('\0') {
                return Some(LocalHostValidationField::WorkingDirectory);
            }
            let arguments_exceed_limit =
                parse_profile_arguments(arguments_text).map_or(true, |args| {
                    args.iter()
                        .any(|argument| argument.len() > 16 * 1024 || argument.contains('\0'))
                });
            Some(if arguments_exceed_limit {
                LocalHostValidationField::Arguments
            } else {
                LocalHostValidationField::Environment
            })
        }
        _ => None,
    }
}

pub(super) struct LocalHostState {
    pub(super) service: Option<ProfileService>,
    pub(super) shell_candidates: Vec<LocalShellCandidate>,
    pub(super) shell_discovery_loading: bool,
    pub(super) shell_discovery_loaded: bool,
    pub(super) shell_discovery_error: Option<String>,
    shell_discovery_generation: u64,
    shell_discovery_cancellation: Option<CancellationToken>,
    pub(super) templates: Vec<VersionedProfile>,
    pub(super) rows: Vec<VersionedProfile>,
    pub(super) selected_id: Option<String>,
    pub(super) selected: Option<VersionedProfile>,
    pub(super) editor: Option<LocalHostEditor>,
    pub(super) editor_load_intent: Option<LocalHostEditorLoadIntent>,
    pub(super) editor_load_pending: bool,
    pub(super) editor_load_error: Option<String>,
    pub(super) loading: bool,
    pub(super) saving: bool,
    pub(super) save_outcome_unknown: bool,
    pub(super) cleanup_pending: bool,
    startup_recovery_checked: bool,
    pub(super) pending_delete: Option<VersionedProfile>,
    pub(super) status: Option<String>,
    pub(super) delete_checking: bool,
    pub(super) readback_in_progress: bool,
    pub(super) unknown_readback: Option<VersionedProfile>,
    pub(super) unknown_target_missing: bool,
    pub(super) pending_action: Option<LocalHostPendingAction>,
    unknown_mutation: Option<LocalHostUnknownMutation>,
    unknown_save_recovery: Option<LocalHostSaveRecoveryToken>,
    generation: u64,
    delete_check_generation: u64,
    editor_load_generation: u64,
    editor_generation: u64,
    default_target_generation: u64,
    pub(super) default_target_request: Option<LocalHostDefaultRequest>,
}

struct LocalHostCatalogLoad {
    rows: Vec<VersionedProfile>,
    templates: Vec<VersionedProfile>,
    save_readback: Option<Option<VersionedProfile>>,
    startup_recovery: Option<Result<CredentialCleanupStatus, AppError>>,
}

impl Default for LocalHostState {
    fn default() -> Self {
        Self {
            service: None,
            shell_candidates: Vec::new(),
            shell_discovery_loading: false,
            shell_discovery_loaded: false,
            shell_discovery_error: None,
            shell_discovery_generation: 0,
            shell_discovery_cancellation: None,
            templates: Vec::new(),
            rows: Vec::new(),
            selected_id: None,
            selected: None,
            editor: None,
            editor_load_intent: None,
            editor_load_pending: false,
            editor_load_error: None,
            loading: false,
            saving: false,
            save_outcome_unknown: false,
            cleanup_pending: false,
            startup_recovery_checked: false,
            pending_delete: None,
            status: None,
            delete_checking: false,
            readback_in_progress: false,
            unknown_readback: None,
            unknown_target_missing: false,
            pending_action: None,
            unknown_mutation: None,
            unknown_save_recovery: None,
            generation: 0,
            delete_check_generation: 0,
            editor_load_generation: 0,
            editor_generation: 0,
            default_target_generation: 0,
            default_target_request: None,
        }
    }
}

impl LocalHostState {
    pub(super) fn set_service(&mut self, service: ProfileService) {
        self.service = Some(service);
    }

    fn invalidate_default_target_resolution(&mut self) {
        self.default_target_generation = self.default_target_generation.wrapping_add(1);
        self.default_target_request = None;
    }

    fn accepts_default_target_generation(&self, generation: u64) -> bool {
        self.default_target_generation == generation
    }

    fn complete_shell_discovery(&mut self, result: Result<Vec<LocalShellCandidate>, AppError>) {
        self.shell_discovery_cancellation = None;
        self.shell_discovery_loading = false;
        match result {
            Ok(candidates) => {
                self.shell_candidates = candidates;
                self.shell_discovery_loaded = true;
                self.shell_discovery_error = None;
            }
            Err(error) if error.public_code() == PublicErrorCode::Cancelled => {
                self.shell_discovery_error = None;
            }
            Err(error) => {
                self.shell_discovery_error = Some(super::panel::localized_error(&error));
            }
        }
    }

    fn cancel_shell_discovery(&mut self) {
        self.shell_discovery_generation = self.shell_discovery_generation.wrapping_add(1);
        if let Some(cancellation) = self.shell_discovery_cancellation.take() {
            cancellation.cancel();
        }
        self.shell_discovery_loading = false;
    }

    pub(super) fn mutation_blocked(&self) -> bool {
        self.saving
            || self.save_outcome_unknown
            || self.cleanup_pending
            || self.delete_checking
            || self.readback_in_progress
            || self.editor_load_intent.is_some()
    }

    fn operation_in_progress(&self) -> bool {
        self.saving || self.delete_checking || self.readback_in_progress || self.editor_load_pending
    }

    fn begin_list_load(&mut self, explicit_readback: bool) -> Option<u64> {
        if self.saving || self.readback_in_progress {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.loading = true;
        self.readback_in_progress = explicit_readback;
        if explicit_readback {
            self.unknown_readback = None;
            self.unknown_target_missing = false;
        }
        Some(self.generation)
    }

    fn accepts_editor_load(
        &self,
        profile_id: &str,
        mode: LocalHostEditorMode,
        generation: u64,
    ) -> bool {
        self.editor_load_pending
            && self.editor_load_intent.as_ref().is_some_and(|intent| {
                intent.profile_id == profile_id
                    && intent.mode == mode
                    && intent.generation == generation
            })
    }

    pub(super) fn cancel_editor_load(&mut self) {
        self.editor_load_generation = self.editor_load_generation.wrapping_add(1);
        self.editor_load_pending = false;
        self.editor_load_intent = None;
        self.editor_load_error = None;
    }

    pub(super) fn can_cancel_editor_load(&self) -> bool {
        self.editor_load_intent.is_some()
            && !self.saving
            && !self.save_outcome_unknown
            && !self.delete_checking
            && !self.readback_in_progress
    }
}

impl ConnectionsPanel {
    pub(super) fn select_local_host_section(
        &mut self,
        section: LocalHostEditorSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.local_hosts.editor.as_mut()
            && editor.section != section
        {
            editor.scroll_handle.set_offset(Default::default());
            editor.section = section;
            self.focus_editor_primary_input(window, cx);
            cx.notify();
        }
    }

    pub(super) fn use_local_profile(&mut self, profile_id: String, cx: &mut Context<Self>) {
        let Some(editor) = self.local_hosts.editor.as_ref() else {
            return;
        };
        let expected = read_editor_baseline(editor, cx);
        self.resolve_local_profile_target(Some(profile_id), Some(expected), cx);
    }

    pub(super) fn selected_local_profile_id(&self, cx: &Context<Self>) -> Option<String> {
        let editor = self.local_hosts.editor.as_ref()?;
        let current = read_editor_baseline(editor, cx);
        let mut matches = self.local_hosts.templates.iter().filter(|row| {
            row.profile.shell == current.shell
                && row.profile.cwd.as_deref().unwrap_or_default() == current.cwd
                && format_list(&row.profile.args, ListSeparator::Lines) == current.args
                && format_environment(&row.profile.env) == current.env
        });
        let first = matches.next()?;
        matches.next().is_none().then(|| first.profile.id.clone())
    }

    pub(super) fn set_local_host_picker_path(
        &mut self,
        target: HostFilePickerTarget,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self.local_hosts.editor.as_mut() else {
            return false;
        };
        let input = match target {
            HostFilePickerTarget::LocalShell => &editor.shell,
            HostFilePickerTarget::LocalWorkingDirectory => &editor.cwd,
            _ => return false,
        };
        input.update(cx, |state, cx| state.set_value(path.to_owned(), window, cx));
        self.refresh_local_host_dirty(cx);
        true
    }

    fn resolve_local_profile_target(
        &mut self,
        profile_id: Option<String>,
        explicit_override: Option<LocalHostInputBaseline>,
        cx: &mut Context<Self>,
    ) {
        if self.local_hosts.mutation_blocked() || self.saving || self.save_outcome_unknown {
            return;
        }
        let Some(service) = self.local_hosts.service.clone() else {
            self.status = Some(
                crate::locale::text(
                    "The default terminal Profile service is not ready. You can continue manually.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        let Some(editor_id) = self
            .local_hosts
            .editor
            .as_ref()
            .map(|editor| editor.profile_id.clone())
        else {
            return;
        };
        self.local_hosts.default_target_request = Some(LocalHostDefaultRequest {
            profile_id: profile_id.clone(),
            explicit_override: explicit_override.clone(),
        });
        self.local_hosts.default_target_generation =
            self.local_hosts.default_target_generation.wrapping_add(1);
        let default_generation = self.local_hosts.default_target_generation;
        let editor_generation = self.local_hosts.editor_generation;
        let executor = self.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    match profile_id {
                        Some(id) => service
                            .local_session_target(&id)
                            .await?
                            .ok_or_else(|| AppError::not_found("The profile no longer exists; reload and try again")),
                        None => service.default_local_session_target().await,
                    }
                })
                .await;
            let _ = this.update_in(cx, move |panel, window, cx| {
                if !panel
                    .local_hosts
                    .accepts_default_target_generation(default_generation)
                    || panel.local_hosts.editor_generation != editor_generation
                    || panel
                        .local_hosts
                        .editor
                        .as_ref()
                        .map(|editor| editor.profile_id.as_str())
                        != Some(editor_id.as_str())
                    || panel.active_editor_kind != Some(ConnectionsEditorKind::Local)
                {
                    return;
                }
                panel.local_hosts.default_target_request = None;
                if panel.local_hosts.mutation_blocked()
                    || panel.saving
                    || panel.save_outcome_unknown
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(target) => match local_target_to_profile_fields(target) {
                        Ok((shell, args, cwd, env)) => {
                            if let Some(editor) = panel.local_hosts.editor.as_mut() {
                                let current = read_editor_baseline(editor, cx);
                                let projection = if let Some(expected) = explicit_override.as_ref()
                                {
                                    project_explicit_local_defaults(
                                        expected,
                                        &current,
                                        LocalHostDefaultValues {
                                            shell,
                                            cwd: cwd.unwrap_or_default(),
                                            args: format_list(&args, ListSeparator::Lines),
                                            env: format_environment(&env),
                                        },
                                        &editor.baseline,
                                    )
                                } else {
                                    project_untouched_local_defaults(
                                        &editor.baseline,
                                        &current,
                                        LocalHostDefaultValues {
                                            shell,
                                            cwd: cwd.unwrap_or_default(),
                                            args: format_list(&args, ListSeparator::Lines),
                                            env: format_environment(&env),
                                        },
                                    )
                                };
                                if let Some(value) = projection.shell {
                                    editor
                                        .shell
                                        .update(cx, |state, cx| state.set_value(value, window, cx));
                                }
                                if let Some(value) = projection.cwd {
                                    editor
                                        .cwd
                                        .update(cx, |state, cx| state.set_value(value, window, cx));
                                }
                                if let Some(value) = projection.args {
                                    editor
                                        .args
                                        .update(cx, |state, cx| state.set_value(value, window, cx));
                                }
                                if let Some(value) = projection.env {
                                    editor
                                        .env
                                        .update(cx, |state, cx| state.set_value(value, window, cx));
                                }
                                editor.baseline = projection.baseline;
                                editor.dirty = editor.is_dirty(cx);
                            }
                            panel.status = None;
                        }
                        Err(message) => panel.status = Some(message),
                    },
                    Err(error) => panel.status = Some(super::panel::localized_error(&error)),
                }
                panel.local_hosts.status = panel.status.clone();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_local_host_background_requests(&mut self) {
        self.local_hosts.invalidate_default_target_resolution();
        self.cancel_local_shell_discovery();
    }

    pub(super) fn resume_local_host_default_target(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.local_hosts.default_target_request.take() {
            self.resolve_local_profile_target(request.profile_id, request.explicit_override, cx);
        }
    }

    pub(super) fn resume_local_shell_discovery(&mut self, cx: &mut Context<Self>) {
        if self.local_hosts.editor.is_some()
            && self.active_editor_kind == Some(ConnectionsEditorKind::Local)
            && !self.local_hosts.shell_discovery_loading
        {
            self.refresh_local_shell_candidates(cx);
        }
    }

    pub(super) fn refresh_local_shell_candidates(&mut self, cx: &mut Context<Self>) {
        if self.local_hosts.editor.is_none()
            || self.active_editor_kind != Some(ConnectionsEditorKind::Local)
        {
            return;
        }
        let Some(service) = self.local_hosts.service.clone() else {
            self.local_hosts.shell_discovery_loading = false;
            self.local_hosts.shell_discovery_error = Some(
                crate::locale::text(
                    "Shell discovery is unavailable. Enter a program path manually.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };

        self.cancel_local_shell_discovery();
        let generation = self.local_hosts.shell_discovery_generation;
        let editor_generation = self.local_hosts.editor_generation;
        let cancellation = CancellationToken::new();
        self.local_hosts.shell_discovery_cancellation = Some(cancellation.clone());
        self.local_hosts.shell_discovery_loading = true;
        self.local_hosts.shell_discovery_error = None;
        let executor = self.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |task_cancellation| async move {
                    service.discover_local_shells(task_cancellation).await
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.local_hosts.shell_discovery_generation != generation
                    || panel.local_hosts.editor_generation != editor_generation
                    || panel.local_hosts.editor.is_none()
                {
                    return;
                }
                panel.local_hosts.complete_shell_discovery(result);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_local_shell_discovery(&mut self) {
        self.local_hosts.cancel_shell_discovery();
    }

    pub(super) fn select_local_shell_candidate(
        &mut self,
        candidate_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(candidate) = self
            .local_hosts
            .shell_candidates
            .iter()
            .find(|candidate| candidate.id() == candidate_id)
            .cloned()
        else {
            return false;
        };
        let (shell, arguments) = match local_shell_candidate_fields(&candidate) {
            Ok(fields) => fields,
            Err(message) => {
                self.local_hosts.shell_discovery_error = Some(message);
                cx.notify();
                return false;
            }
        };
        let Some((shell_input, args_input)) = self
            .local_hosts
            .editor
            .as_ref()
            .map(|editor| (editor.shell.clone(), editor.args.clone()))
        else {
            return false;
        };
        self.local_hosts.invalidate_default_target_resolution();
        shell_input.update(cx, |state, cx| state.set_value(shell, window, cx));
        args_input.update(cx, |state, cx| state.set_value(arguments, window, cx));
        self.local_hosts.shell_discovery_error = None;
        self.refresh_local_host_dirty(cx);
        true
    }

    pub(super) fn select_local_host_group_after_inline_create(
        &mut self,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = local_host_group_options(&self.groups, Some(&group_id));
        let Some(editor) = self.local_hosts.editor.as_mut() else {
            return;
        };
        editor.group_select.update(cx, |select, cx| {
            select.set_items(options, window, cx);
            select.set_selected_value(&Some(group_id.clone()), window, cx);
            select.focus(window, cx);
        });
        editor.group_id = Some(group_id);
        editor.validation_issue = None;
        editor.validation_field = None;
        self.refresh_local_host_dirty(cx);
    }

    pub(crate) fn reload_local_hosts(&mut self, cx: &mut Context<Self>) {
        self.load_local_profiles(false, cx);
    }

    pub(super) fn review_local_host_unknown(&mut self, cx: &mut Context<Self>) {
        if (!self.local_hosts.save_outcome_unknown && !self.local_hosts.cleanup_pending)
            || self.local_hosts.operation_in_progress()
        {
            return;
        }
        self.load_local_profiles(true, cx);
    }

    pub(super) fn retry_local_host_editor_load(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local_hosts.editor_load_pending
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
            || self.local_hosts.delete_checking
            || self.local_hosts.readback_in_progress
        {
            return;
        }
        let Some(intent) = self.local_hosts.editor_load_intent.clone() else {
            return;
        };
        self.load_local_profile_editor(intent.profile_id, intent.mode, window, cx);
    }

    pub(super) fn use_local_host_readback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.local_hosts.save_outcome_unknown || self.local_hosts.operation_in_progress() {
            return;
        }
        let Some(snapshot) = self.local_hosts.unknown_readback.clone() else {
            self.status = Some(
                crate::locale::text("There is no local host readback result to apply yet.")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        match self.local_hosts.unknown_mutation.clone() {
            Some(LocalHostUnknownMutation::Save { profile_id })
                if snapshot.profile.id == profile_id =>
            {
                cx.emit(saved_selection_event(SavedSelectionTarget::LocalProfile(
                    snapshot.profile.id.clone(),
                )));
                self.local_hosts.editor = Some(self.make_local_host_editor(
                    profile_to_draft(&snapshot.profile),
                    Some(snapshot.revision.clone()),
                    LocalHostEditorMode::Edit,
                    window,
                    cx,
                ));
                self.active_editor_kind = Some(ConnectionsEditorKind::Local);
                self.refresh_local_shell_candidates(cx);
                self.local_hosts.selected_id = Some(snapshot.profile.id.clone());
                let mut visible_snapshot = snapshot.clone();
                visible_snapshot.profile.env.clear();
                self.local_hosts.selected = Some(visible_snapshot);
                self.clear_local_host_unknown();
                self.status = Some(crate::locale::text(
                    "The current stored version is now loaded; the previous save was not replayed.",
                ).to_string());
            }
            Some(LocalHostUnknownMutation::Delete { profile_id, .. })
                if snapshot.profile.id == profile_id =>
            {
                self.local_hosts.selected_id = Some(profile_id.clone());
                self.local_hosts.selected = Some(snapshot.clone());
                self.local_hosts.pending_delete = None;
                self.clear_local_host_unknown();
                self.status = Some(crate::locale::text(
                    "The local host still exists. Start and confirm a new delete request if needed.",
                ).to_string());
            }
            _ => {
                self.status = Some(
                    crate::locale::text(
                        "The readback does not match the pending operation; writes remain blocked.",
                    )
                    .to_string(),
                );
            }
        }
        cx.notify();
    }

    pub(super) fn continue_local_host_with_draft(&mut self, cx: &mut Context<Self>) {
        if !self.local_hosts.save_outcome_unknown || self.local_hosts.operation_in_progress() {
            return;
        }
        let Some(operation) = self.local_hosts.unknown_mutation.clone() else {
            return;
        };
        match operation {
            LocalHostUnknownMutation::Save { profile_id } => {
                let latest = self
                    .local_hosts
                    .unknown_readback
                    .as_ref()
                    .filter(|row| row.profile.id == profile_id)
                    .cloned();
                let missing = self.local_hosts.unknown_target_missing;
                let Some(editor) = self.local_hosts.editor.as_mut() else {
                    return;
                };
                if let Some(latest) = latest {
                    editor.revision = Some(latest.revision);
                } else if missing {
                    editor.revision = None;
                } else {
                    self.status = Some(crate::locale::text(
                        "Read the local host back and confirm its current version before continuing.",
                    ).to_string());
                    cx.notify();
                    return;
                }
                self.clear_local_host_unknown();
                self.status = Some(crate::locale::text(
                    "Readback is complete and the draft is preserved. Saving again will start a new CAS write.",
                ).to_string());
            }
            LocalHostUnknownMutation::Delete { .. } => {
                self.status = Some(crate::locale::text(
                    "A delete confirmation is never retried. Apply the readback, then start a new delete request.",
                ).to_string());
                cx.notify();
                return;
            }
        }
        cx.notify();
    }

    pub(crate) fn begin_create_local_host(
        &mut self,
        group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_local_host_action(LocalHostPendingAction::Create(group_id), window, cx);
    }

    pub(crate) fn begin_edit_local_host(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_local_host_action(LocalHostPendingAction::Edit(profile_id), window, cx);
    }

    pub(crate) fn begin_duplicate_local_host(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_local_host_action(LocalHostPendingAction::Duplicate(profile_id), window, cx);
    }

    pub(crate) fn select_local_host(
        &mut self,
        profile_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_host_editor_replacement(cx) {
            return;
        }
        if self.local_hosts.mutation_blocked() {
            self.status = Some(crate::locale::text(
                "A local host operation is saving or awaiting reconciliation; switching is unavailable.",
            ).to_string());
            cx.notify();
            return;
        }
        if self.local_hosts.editor.is_some() && self.local_host_is_dirty(cx) {
            self.local_hosts.pending_action = Some(LocalHostPendingAction::Select(profile_id));
            self.begin_editor_discard_confirmation(window, cx);
            self.status = Some(
                crate::locale::text(
                    "The local host has unsaved changes. Confirm discard before switching.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.cancel_local_host_background_requests();
        self.local_hosts.editor = None;
        self.active_editor_kind = None;
        self.load_local_host_selection(profile_id, cx);
    }

    pub(super) fn request_connect_local_host(
        &mut self,
        profile_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.local_hosts.save_outcome_unknown {
            self.status = Some(
                crate::locale::text(
                    "The local host write is not reconciled yet, so it cannot be launched now.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if !self
            .local_hosts
            .rows
            .iter()
            .any(|row| row.profile.id == profile_id)
        {
            self.status = Some(
                crate::locale::text(
                    "The local host is no longer in the current list. Refresh and try again.",
                )
                .to_string(),
            );
            self.reload_local_hosts(cx);
            return;
        }
        cx.emit(ConnectionsEvent::ConnectLocalProfileRequested { profile_id });
    }

    fn set_local_host_validation(
        &mut self,
        message: String,
        field: Option<LocalHostValidationField>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.local_hosts.editor.as_mut() else {
            self.status = Some(message);
            cx.notify();
            return;
        };
        editor.validation_issue = Some(message.clone());
        editor.validation_field = field;
        if let Some(field) = field {
            editor.section = field.section();
        }
        let focus = field.map(|field| local_host_focus_handle(editor, field, cx));
        let editor_name_id = editor.name.entity_id();
        let generation = self.local_hosts.editor_generation;
        self.status = Some(message.clone());
        self.local_hosts.status = self.status.clone();
        if let Some(focus) = focus {
            let panel_entity = cx.entity().clone();
            window.on_next_frame(move |window, app| {
                panel_entity.update(app, |panel, cx| {
                    if panel.pending_editor_discard || panel.presentation.shows_group_editor() {
                        return;
                    }
                    let Some(editor) = panel.local_hosts.editor.as_ref() else {
                        return;
                    };
                    if panel.local_hosts.editor_generation != generation
                        || editor.name.entity_id() != editor_name_id
                        || editor.validation_issue.as_deref() != Some(message.as_str())
                        || editor.validation_field != field
                    {
                        return;
                    }
                    window.focus(&focus, cx);
                });
            });
        }
        cx.notify();
    }

    pub(super) fn save_local_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_conflict_reload_mutation(cx) {
            return;
        }
        if self.saving || self.save_outcome_unknown {
            self.status = Some(crate::locale::text(
                "A remote host save is active or unresolved, so a local host cannot be saved yet.",
            ).to_string());
            cx.notify();
            return;
        }
        if self.local_hosts.mutation_blocked() {
            self.status = Some(
                crate::locale::text(
                    "A local host operation is active or unresolved. Wait or read it back first.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is read-only during recovery; local hosts cannot be saved.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(editor) = self.local_hosts.editor.as_ref() else {
            return;
        };
        if editor.group_id.as_deref().is_some_and(|id| {
            self.group_revision.is_none() || !self.groups.iter().any(|group| group.id == id)
        }) {
            self.set_local_host_validation(
                crate::locale::text(
                    "The selected group could not be verified. Refresh groups or choose Ungrouped.",
                )
                .to_string(),
                Some(LocalHostValidationField::Group),
                window,
                cx,
            );
            return;
        }
        let (draft, revision, profile_id) =
            match self.local_hosts.editor.as_ref().unwrap().draft(cx) {
                Ok(draft) => {
                    let editor = self.local_hosts.editor.as_ref().unwrap();
                    (draft, editor.revision.clone(), editor.profile_id.clone())
                }
                Err((field, message)) => {
                    self.set_local_host_validation(message, Some(field), window, cx);
                    return;
                }
            };
        if self.local_hosts.default_target_request.is_some() {
            self.local_hosts.status = Some(
                crate::locale::text("The launch configuration is loading. Wait before saving.")
                    .to_string(),
            );
            self.status = self.local_hosts.status.clone();
            cx.notify();
            return;
        }
        if self
            .local_hosts
            .editor
            .as_ref()
            .is_some_and(|editor| !editor.needs_save(cx))
        {
            self.status = Some(crate::locale::text("There are no changes to save.").to_string());
            cx.notify();
            return;
        }
        let draft = match local_host_draft(draft) {
            Ok(draft) => draft,
            Err(error) => {
                self.status = Some(super::panel::localized_error(&error));
                cx.notify();
                return;
            }
        };
        let service = self.hosts.clone();
        let executor = self.executor.clone();
        let id = profile_id.clone();
        self.local_hosts.invalidate_default_target_resolution();
        self.local_hosts.saving = true;
        self.local_hosts.status = Some(crate::locale::text("Saving local host…").to_string());
        self.status = self.local_hosts.status.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    service
                        .save_local_host_recoverable(draft, revision, cancel)
                        .await
                })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_local_host_save(id, result, window, cx)
            });
        })
        .detach();
    }

    fn finish_local_host_save(
        &mut self,
        profile_id: String,
        result: Result<RecoverableLocalHostSaveOutcome, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.local_hosts.saving = false;
        let (result, unknown_receipt) = match result {
            Ok(RecoverableLocalHostSaveOutcome::Saved {
                host,
                credential_cleanup,
            }) => (Ok((host, credential_cleanup)), false),
            Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown { error, recovery }) => {
                self.local_hosts.unknown_save_recovery = Some(recovery);
                (Err(error), true)
            }
            Err(error) => (Err(error), false),
        };
        match result {
            Ok((host, credential_cleanup)) => {
                let saved = local_host_projection(host, BTreeMap::new());
                let saved_profile_id = saved.profile.id.clone();
                self.local_hosts.selected_id = Some(saved_profile_id.clone());
                self.local_hosts.selected = Some(saved.clone());
                upsert_profile(&mut self.local_hosts.rows, saved);
                cx.emit(saved_selection_event(SavedSelectionTarget::LocalProfile(
                    saved_profile_id,
                )));
                self.local_hosts.pending_delete = None;
                self.close_unified_editor(window, cx);
                self.local_hosts.cleanup_pending =
                    matches!(credential_cleanup, CredentialCleanupStatus::Deferred { .. });
                let success_status = match credential_cleanup {
                    CredentialCleanupStatus::Complete => {
                        crate::locale::text("Local host saved.").to_string()
                    }
                    CredentialCleanupStatus::Deferred { remaining } => crate::locale::text(
                        format!("Local host saved; {remaining} old credentials await cleanup."),
                    )
                    .to_string(),
                };
                self.local_hosts.status = Some(success_status.clone());
                self.status = Some(success_status);
                self.reload_local_hosts(cx);
            }
            Err(error) => {
                if let Some(editor) = self.local_hosts.editor.as_mut() {
                    editor.external_conflict = error.public_code() == PublicErrorCode::Conflict;
                    editor.validation_issue = None;
                    editor.validation_field = None;
                }
                if unknown_receipt || error.public_code() == PublicErrorCode::OutcomeUnknown {
                    self.local_hosts.save_outcome_unknown = true;
                    self.local_hosts.unknown_mutation =
                        Some(LocalHostUnknownMutation::Save { profile_id });
                    self.local_hosts.unknown_readback = None;
                    self.local_hosts.unknown_target_missing = false;
                    self.local_hosts.status = Some(crate::locale::text(
                        "The save result is unknown and the draft is preserved. Read it back before any retry.",
                    ).to_string());
                } else {
                    let message = super::panel::localized_error(&error);
                    let arguments_text = self
                        .local_hosts
                        .editor
                        .as_ref()
                        .map(|editor| editor.args.read(cx).value().to_string())
                        .unwrap_or_default();
                    let field = if error.public_code() == PublicErrorCode::Invalid {
                        let working_directory = self
                            .local_hosts
                            .editor
                            .as_ref()
                            .map(|editor| editor.cwd.read(cx).value().to_string())
                            .unwrap_or_default();
                        local_host_validation_field(
                            crate::locale::static_text(error.public_message()),
                            &arguments_text,
                            &working_directory,
                        )
                    } else {
                        None
                    };
                    if let Some(field) = field {
                        self.set_local_host_validation(message, Some(field), window, cx);
                    } else {
                        self.local_hosts.status = Some(message);
                    }
                    if error.public_code() == PublicErrorCode::Conflict {
                        self.reload_local_hosts(cx);
                    }
                }
                if self.status.as_ref() != self.local_hosts.status.as_ref() {
                    self.status = self.local_hosts.status.clone();
                }
            }
        }
        cx.notify();
    }

    pub(super) fn discard_local_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.local_hosts.mutation_blocked() {
            return;
        }
        self.cancel_local_host_background_requests();
        self.local_hosts.editor = None;
        self.pending_editor_discard = false;
        self.active_editor_kind = None;
        let action = self.local_hosts.pending_action.take();
        self.local_hosts.status = None;
        self.status = None;
        cx.notify();
        if let Some(action) = action {
            self.execute_local_host_action(action, window, cx);
        }
    }

    pub(super) fn keep_local_host_editor(&mut self) {
        self.local_hosts.pending_action = None;
    }

    pub(super) fn has_pending_local_host_action(&self) -> bool {
        self.local_hosts.pending_action.is_some()
    }

    pub(super) fn clear_local_host_editor_for_unified_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_local_host_background_requests();
        self.local_hosts.cancel_editor_load();
        self.local_hosts.editor_generation = self.local_hosts.editor_generation.wrapping_add(1);
        if let Some(editor) = self.local_hosts.editor.as_ref() {
            editor.env.update(cx, |state, cx| {
                state.set_value(String::new(), window, cx);
            });
        }
        self.local_hosts.editor = None;
        self.local_hosts.pending_action = None;
        self.local_hosts.status = None;
    }

    pub(crate) fn local_host_is_dirty(&self, cx: &gpui_kit::App) -> bool {
        self.local_hosts
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx))
    }

    pub(crate) fn request_delete_local_host(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local_hosts.mutation_blocked()
            || self.configuration_mutation_busy
            || self.has_active_or_pending_deletion()
            || self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
        {
            let message =
                if self.configuration_mutation_busy || self.has_active_or_pending_deletion() {
                    crate::locale::text(
                    "Finish or cancel the current deletion confirmation before starting another.",
                )
                .to_string()
                } else {
                    crate::locale::text(
                        "The current configuration state does not allow deleting this local host.",
                    )
                    .to_string()
                };
            self.status = Some(message.clone());
            cx.emit(ConnectionsEvent::DeletionNotice { message });
            cx.notify();
            return;
        }
        if self.local_host_is_dirty(cx) {
            self.local_hosts.pending_action = Some(LocalHostPendingAction::Delete(profile_id));
            self.begin_editor_discard_confirmation(window, cx);
            let message =
                crate::locale::text("Resolve the local editor draft before confirming deletion.")
                    .to_string();
            self.status = Some(message.clone());
            cx.emit(ConnectionsEvent::DeletionNotice { message });
            cx.notify();
            return;
        }
        let service = self.hosts.clone();
        let executor = self.executor.clone();
        let generation = self.local_hosts.delete_check_generation.wrapping_add(1);
        self.local_hosts.delete_check_generation = generation;
        self.local_hosts.delete_checking = true;
        self.local_hosts.pending_delete = None;
        self.status = Some(crate::locale::text("Checking the delete target…").to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let id = local_host_id(&profile_id)?;
                    Ok(service
                        .load_local_host(&id)
                        .await?
                        .map(|host| local_host_projection(host, BTreeMap::new())))
                })
                .await;
            let _ = this.update_in(cx, |panel, _window, cx| {
                if !panel.local_hosts.delete_checking
                    || panel.local_hosts.delete_check_generation != generation
                {
                    return;
                }
                panel.local_hosts.delete_checking = false;
                if panel.recovery.mode == ConfigurationMode::ReadOnlyRecovery
                    || panel.configuration_mutation_busy
                    || panel.has_active_or_pending_deletion()
                    || panel.editor_open()
                    || panel.presentation.shows_group_editor()
                    || panel.local_hosts.saving
                    || panel.local_hosts.save_outcome_unknown
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Some(snapshot)) => {
                        panel.local_hosts.pending_delete = Some(snapshot);
                        panel.status = None;
                    }
                    Ok(None) => {
                        let message = crate::locale::text(
                            "The local host no longer exists. Refreshing the list.",
                        )
                        .to_string();
                        panel.status = Some(message.clone());
                        cx.emit(ConnectionsEvent::DeletionNotice { message });
                        panel.reload_local_hosts(cx);
                    }
                    Err(error) => {
                        let message = super::panel::localized_error(&error);
                        panel.status = Some(message.clone());
                        cx.emit(ConnectionsEvent::DeletionNotice { message });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn cancel_delete_local_host(&mut self, cx: &mut Context<Self>) {
        if self.local_hosts.delete_checking {
            self.local_hosts.delete_check_generation =
                self.local_hosts.delete_check_generation.wrapping_add(1);
            self.local_hosts.delete_checking = false;
            self.local_hosts.pending_delete = None;
            self.status = None;
            cx.notify();
            return;
        }
        if !self.local_hosts.saving && !self.local_hosts.save_outcome_unknown {
            self.local_hosts.pending_delete = None;
            cx.notify();
        }
    }

    pub(crate) fn confirm_delete_local_host(&mut self, cx: &mut Context<Self>) {
        if self.local_hosts.mutation_blocked()
            || self.local_hosts.loading
            || self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
        {
            return;
        }
        let Some(pending) = self.local_hosts.pending_delete.clone() else {
            return;
        };
        let profile_id = pending.profile.id.clone();
        let revision = pending.revision.clone();
        let service = self.hosts.clone();
        let executor = self.executor.clone();
        self.local_hosts.saving = true;
        self.status = Some(crate::locale::text("Deleting local host…").to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let expected_revision = revision.clone();
            let id = profile_id.clone();
            let result = executor
                .run(move |_| async move {
                    let id = local_host_id(&id)?;
                    service.delete_local_host(&id, &expected_revision).await
                })
                .await;
            let _ = this.update_in(cx, |panel, _window, cx| {
                panel.finish_local_host_delete(profile_id, revision, result, cx)
            });
        })
        .detach();
    }

    fn finish_local_host_delete(
        &mut self,
        profile_id: String,
        revision: ConfigRevision,
        result: Result<HostDeletionReceipt, AppError>,
        cx: &mut Context<Self>,
    ) {
        self.local_hosts.saving = false;
        match result {
            Ok(receipt) => {
                self.local_hosts.pending_delete = None;
                self.local_hosts
                    .rows
                    .retain(|row| row.profile.id != profile_id);
                if self.local_hosts.selected_id.as_deref() == Some(profile_id.as_str()) {
                    self.local_hosts.selected_id = None;
                    self.local_hosts.selected = None;
                }
                self.local_hosts.cleanup_pending = matches!(
                    receipt.credential_cleanup,
                    CredentialCleanupStatus::Deferred { .. }
                );
                let message = match receipt.credential_cleanup {
                    CredentialCleanupStatus::Complete => {
                        crate::locale::text("Local host deleted.").to_string()
                    }
                    CredentialCleanupStatus::Deferred { remaining } => crate::locale::text(
                        format!("Local host deleted; {remaining} old credentials await cleanup."),
                    )
                    .to_string(),
                };
                self.status = Some(message.clone());
                self.reload(cx);
                self.reload_local_hosts(cx);
                cx.emit(ConnectionsEvent::LocalHostDeletionFinished { message });
            }
            Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                self.local_hosts.save_outcome_unknown = true;
                self.local_hosts.unknown_mutation = Some(LocalHostUnknownMutation::Delete {
                    profile_id,
                    revision,
                });
                self.local_hosts.unknown_readback = None;
                self.local_hosts.unknown_target_missing = false;
                self.status = Some(
                    crate::locale::text(
                        "The delete result is unknown. Read the list back; do not confirm again.",
                    )
                    .to_string(),
                );
            }
            Err(error) if error.public_code() == PublicErrorCode::NotFound => {
                self.local_hosts.pending_delete = None;
                let message =
                    crate::locale::text("The local host no longer exists. Refreshing the list.")
                        .to_string();
                self.status = Some(message.clone());
                self.reload(cx);
                self.reload_local_hosts(cx);
                cx.emit(ConnectionsEvent::LocalHostDeletionFinished { message });
            }
            Err(error) => {
                self.local_hosts.pending_delete = None;
                let message = super::panel::localized_error(&error);
                self.status = Some(message.clone());
                if error.public_code() == PublicErrorCode::Conflict {
                    self.reload(cx);
                    self.reload_local_hosts(cx);
                }
                cx.emit(ConnectionsEvent::LocalHostDeletionFinished { message });
            }
        }
        self.local_hosts.status = self.status.clone();
        cx.notify();
    }

    fn load_local_profiles(&mut self, explicit_readback: bool, cx: &mut Context<Self>) {
        let Some(service) = self.local_hosts.service.clone() else {
            return;
        };
        let Some(generation) = self.local_hosts.begin_list_load(explicit_readback) else {
            return;
        };
        let executor = self.executor.clone();
        let hosts = self.hosts.clone();
        let operation = explicit_readback
            .then(|| self.local_hosts.unknown_mutation.clone())
            .flatten();
        let startup_recovery = !self.local_hosts.startup_recovery_checked && !explicit_readback;
        let cleanup_pending = explicit_readback && self.local_hosts.cleanup_pending;
        let recovery = explicit_readback
            .then(|| self.local_hosts.unknown_save_recovery.clone())
            .flatten();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    let startup_recovery = if startup_recovery {
                        Some(hosts.recover_pending_local_host_save().await)
                    } else {
                        None
                    };
                    let save_readback = match operation {
                        Some(LocalHostUnknownMutation::Save { profile_id }) => {
                            let id = local_host_id(&profile_id)?;
                            let current = hosts.load_local_host(&id).await?;
                            let current = match current {
                                Some(host) => {
                                    let env = hosts.read_local_environment(&host, &cancel).await?;
                                    Some(local_host_projection(host, env))
                                }
                                None => None,
                            };
                            let cleanup = match recovery {
                                Some(recovery) => {
                                    hosts.recover_unknown_local_host_save(&recovery).await?
                                }
                                None => hosts.recover_pending_local_host_save().await?,
                            };
                            if matches!(cleanup, CredentialCleanupStatus::Deferred { .. }) {
                                return Err(AppError::infrastructure(
                                    "Clearing the local host's recovery credential has not finished; check again",
                                ));
                            }
                            Some(current)
                        }
                        Some(LocalHostUnknownMutation::Delete { profile_id, .. }) => {
                            let id = local_host_id(&profile_id)?;
                            let _ = hosts.load_local_host(&id).await?;
                            if matches!(
                                hosts.recover_pending_local_host_save().await?,
                                CredentialCleanupStatus::Deferred { .. }
                            ) {
                                return Err(AppError::infrastructure(
                                    "Clearing the local host's recovery credential has not finished; check again",
                                ));
                            }
                            None
                        }
                        None if cleanup_pending => {
                            if matches!(
                                hosts.recover_pending_local_host_save().await?,
                                CredentialCleanupStatus::Deferred { .. }
                            ) {
                                return Err(AppError::infrastructure(
                                    "Clearing the local host's recovery credential has not finished; check again",
                                ));
                            }
                            None
                        }
                        None => None,
                    };
                    let rows = hosts
                        .list_local_hosts()
                        .await?
                        .into_iter()
                        .map(|host| local_host_projection(host, BTreeMap::new()))
                        .collect();
                    let templates = service.list_profiles().await?;
                    Ok(LocalHostCatalogLoad {
                        rows,
                        templates,
                        save_readback,
                        startup_recovery,
                    })
                })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                if panel.local_hosts.generation != generation {
                    return;
                }
                panel.finish_local_profiles_load(result, explicit_readback, window, cx);
            });
        })
        .detach();
    }

    fn finish_local_profiles_load(
        &mut self,
        result: Result<LocalHostCatalogLoad, AppError>,
        explicit_readback: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.local_hosts.loading = false;
        self.local_hosts.readback_in_progress = false;
        match result {
            Ok(LocalHostCatalogLoad {
                rows,
                templates,
                save_readback,
                startup_recovery,
            }) => {
                self.local_hosts.rows = rows;
                self.local_hosts.templates = templates;
                if let Some(recovery) = startup_recovery {
                    self.local_hosts.startup_recovery_checked = true;
                    match recovery {
                        Ok(CredentialCleanupStatus::Complete) => {
                            self.local_hosts.cleanup_pending = false;
                        }
                        Ok(CredentialCleanupStatus::Deferred { .. }) => {
                            self.local_hosts.cleanup_pending = true;
                            self.status = Some(
                                crate::locale::text(
                                    "Local host credentials still need cleanup. Review and retry.",
                                )
                                .to_string(),
                            );
                        }
                        Err(error) => {
                            self.local_hosts.cleanup_pending = true;
                            self.status = Some(super::panel::localized_error(&error));
                        }
                    }
                }
                self.local_hosts.selected = self
                    .local_hosts
                    .selected_id
                    .as_deref()
                    .and_then(|id| {
                        self.local_hosts
                            .rows
                            .iter()
                            .find(|row| row.profile.id == id)
                    })
                    .cloned();
                if let Some(editor) = self.local_hosts.editor.as_mut()
                    && let Some(current) = self
                        .local_hosts
                        .rows
                        .iter()
                        .find(|row| row.profile.id == editor.profile_id)
                {
                    editor.external_conflict = Some(&current.revision) != editor.revision.as_ref();
                }
                if explicit_readback {
                    if save_readback.is_some() {
                        self.local_hosts.unknown_save_recovery = None;
                    }
                    if self.local_hosts.cleanup_pending && !self.local_hosts.save_outcome_unknown {
                        self.local_hosts.cleanup_pending = false;
                        self.status = Some(
                            crate::locale::text("Local host credential cleanup is complete.")
                                .to_string(),
                        );
                    } else {
                        self.reconcile_local_host_readback(save_readback, cx);
                    }
                } else if self
                    .local_hosts
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.external_conflict)
                {
                    self.status = Some(crate::locale::text(
                        "The local host changed externally. The draft is preserved; read and reconcile before saving.",
                    ).to_string());
                }
            }
            Err(error) => {
                self.status = Some(super::panel::localized_error(&error));
                if explicit_readback {
                    if !self.local_hosts.cleanup_pending {
                        self.local_hosts.save_outcome_unknown = true;
                    }
                } else if !self.local_hosts.startup_recovery_checked {
                    self.local_hosts.cleanup_pending = true;
                }
            }
        }
        self.local_hosts.status = self.status.clone();
        cx.notify();
    }

    fn reconcile_local_host_readback(
        &mut self,
        save_readback: Option<Option<VersionedProfile>>,
        cx: &mut Context<Self>,
    ) {
        let Some(operation) = self.local_hosts.unknown_mutation.clone() else {
            return;
        };
        match operation {
            LocalHostUnknownMutation::Save { profile_id } => {
                let Some(current) = save_readback else {
                    self.status = Some(
                        crate::locale::text("Recovery readback is incomplete; review it again.")
                            .to_string(),
                    );
                    cx.notify();
                    return;
                };
                if current
                    .as_ref()
                    .is_some_and(|row| row.profile.id != profile_id)
                {
                    self.status = Some(
                        crate::locale::text(
                            "The recovery target does not match. Writes remain paused.",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
                self.local_hosts.unknown_readback = current.clone();
                self.local_hosts.unknown_target_missing = current.is_none();
                self.status = Some(match current {
                    Some(_) => crate::locale::text(
                        "The local host was read back. Choose the current version or explicitly keep the draft for a fresh compare-and-save.",
                    ).to_string(),
                    None => crate::locale::text(
                        "The target ID was not found in the readback list. The draft is preserved; choose the next action explicitly.",
                    ).to_string(),
                });
            }
            LocalHostUnknownMutation::Delete {
                profile_id,
                revision,
            } => {
                let current = self
                    .local_hosts
                    .rows
                    .iter()
                    .find(|row| row.profile.id == profile_id)
                    .cloned();
                match current {
                    None => {
                        self.local_hosts.pending_delete = None;
                        self.local_hosts.unknown_readback = None;
                        self.local_hosts.unknown_target_missing = true;
                        self.clear_local_host_unknown();
                        if self.local_hosts.selected_id.as_deref() == Some(profile_id.as_str()) {
                            self.local_hosts.selected_id = None;
                            self.local_hosts.selected = None;
                        }
                        self.status = Some(crate::locale::text(
                            "Readback confirms the local host is absent; the delete result is reconciled.",
                        ).to_string());
                    }
                    Some(snapshot) if snapshot.revision == revision => {
                        self.local_hosts.pending_delete = None;
                        self.local_hosts.unknown_readback = Some(snapshot);
                        self.local_hosts.unknown_target_missing = false;
                        self.clear_local_host_unknown();
                        self.status = Some(crate::locale::text(
                            "Readback confirms the local host still exists. Start and confirm a new delete request if needed.",
                        ).to_string());
                    }
                    Some(snapshot) => {
                        self.local_hosts.pending_delete = None;
                        self.local_hosts.selected_id = Some(profile_id);
                        self.local_hosts.selected = Some(snapshot.clone());
                        self.local_hosts.unknown_readback = Some(snapshot);
                        self.local_hosts.unknown_target_missing = false;
                        self.clear_local_host_unknown();
                        self.status = Some(crate::locale::text(
                            "Readback found a changed local host version. The old delete was not replayed; review the target again.",
                        ).to_string());
                    }
                }
            }
        }
        self.local_hosts.status = self.status.clone();
        cx.notify();
    }

    fn clear_local_host_unknown(&mut self) {
        self.local_hosts.save_outcome_unknown = false;
        self.local_hosts.unknown_mutation = None;
        self.local_hosts.unknown_readback = None;
        self.local_hosts.unknown_target_missing = false;
        self.local_hosts.unknown_save_recovery = None;
    }

    fn dispatch_local_host_action(
        &mut self,
        action: LocalHostPendingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_host_editor_replacement(cx) {
            return;
        }
        if self.local_hosts.mutation_blocked() {
            self.status = Some(crate::locale::text(
                "The local host is saving or awaiting reconciliation; this action is unavailable.",
            ).to_string());
            cx.notify();
            return;
        }
        if self.local_host_is_dirty(cx) {
            self.local_hosts.pending_action = Some(action);
            self.begin_editor_discard_confirmation(window, cx);
            self.status = Some(crate::locale::text(
                "The local host has unsaved changes. Confirm discard to continue the requested action.",
            ).to_string());
            cx.notify();
            return;
        }
        self.cancel_local_host_background_requests();
        self.local_hosts.editor = None;
        self.active_editor_kind = None;
        self.execute_local_host_action(action, window, cx);
    }

    fn execute_local_host_action(
        &mut self,
        action: LocalHostPendingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_local_hosts(cx);
        match action {
            LocalHostPendingAction::Create(group_id) => {
                if group_id
                    .as_ref()
                    .is_some_and(|id| !self.groups.iter().any(|group| &group.id == id))
                {
                    self.status = Some(crate::locale::text(
                        "The target group no longer exists. Refresh groups before creating the local host.",
                    ).to_string());
                    cx.notify();
                    return;
                }
                let sort_order = self
                    .local_hosts
                    .rows
                    .iter()
                    .map(|row| row.profile.sort_order)
                    .max()
                    .map_or(0, |order| order.saturating_add(1));
                let id = uuid::Uuid::new_v4().to_string();
                let draft = ProfileDraft {
                    icon: None,
                    id: Some(id),
                    name: crate::locale::text("Local terminal").to_string(),
                    shell: String::new(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    sidebar_group_id: group_id,
                    sort_order,
                };
                self.local_hosts.editor = Some(self.make_local_host_editor(
                    draft,
                    None,
                    LocalHostEditorMode::Create,
                    window,
                    cx,
                ));
                self.active_editor_kind = Some(ConnectionsEditorKind::Local);
                self.refresh_local_shell_candidates(cx);
                self.status = None;
                self.start_default_local_target_resolution(cx);
            }
            LocalHostPendingAction::Edit(profile_id) => {
                self.load_local_profile_editor(profile_id, LocalHostEditorMode::Edit, window, cx)
            }
            LocalHostPendingAction::Duplicate(profile_id) => self.load_local_profile_editor(
                profile_id,
                LocalHostEditorMode::Duplicate,
                window,
                cx,
            ),
            LocalHostPendingAction::Select(profile_id) => {
                self.load_local_host_selection(profile_id, cx)
            }
            LocalHostPendingAction::Delete(profile_id) => {
                self.request_delete_local_host(profile_id, window, cx)
            }
        }
        cx.notify();
    }

    fn start_default_local_target_resolution(&mut self, cx: &mut Context<Self>) {
        self.resolve_local_profile_target(None, None, cx);
    }

    pub(super) fn load_local_profile_editor(
        &mut self,
        profile_id: String,
        mode: LocalHostEditorMode,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let service = self.hosts.clone();
        self.local_hosts.editor_load_generation =
            self.local_hosts.editor_load_generation.wrapping_add(1);
        let editor_load_generation = self.local_hosts.editor_load_generation;
        self.local_hosts.editor_load_pending = true;
        self.local_hosts.editor_load_error = None;
        self.local_hosts.editor_load_intent = Some(LocalHostEditorLoadIntent {
            profile_id: profile_id.clone(),
            mode,
            generation: editor_load_generation,
        });
        self.active_editor_kind = Some(ConnectionsEditorKind::Local);
        let executor = self.executor.clone();
        self.status = Some(crate::locale::text("Loading local host…").to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let requested_id = profile_id.clone();
            let result = executor
                .run(move |cancel| async move {
                    let id = local_host_id(&requested_id)?;
                    let Some(host) = service.load_local_host(&id).await? else {
                        return Ok(None);
                    };
                    let environment = service.read_local_environment(&host, &cancel).await?;
                    Ok(Some(local_host_projection(host, environment)))
                })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                if !panel
                    .local_hosts
                    .accepts_editor_load(&profile_id, mode, editor_load_generation)
                    || panel.active_editor_kind != Some(ConnectionsEditorKind::Local)
                {
                    return;
                }
                panel.local_hosts.editor_load_pending = false;
                if panel.conflict_reload_in_progress.as_ref()
                    == Some(&super::panel::ConflictReloadTarget::Local(profile_id.clone()))
                {
                    panel.conflict_reload_in_progress = None;
                }
                match result {
                    Ok(Some(snapshot)) => {
                        if snapshot.profile.id != profile_id {
                            let message = crate::locale::text(
                                "The read returned a different Profile ID. The original form was preserved; retry the reload.",
                            ).to_string();
                            panel.local_hosts.editor_load_error = Some(message.clone());
                            panel.status = Some(message.clone());
                            panel.local_hosts.status = Some(message);
                            cx.notify();
                            return;
                        }
                        panel.local_hosts.editor_load_intent = None;
                        panel.local_hosts.editor_load_error = None;
                        let mut draft = profile_to_draft(&snapshot.profile);
                        let revision = if mode == LocalHostEditorMode::Edit {
                            Some(snapshot.revision.clone())
                        } else {
                            draft.id = Some(uuid::Uuid::new_v4().to_string());
                            draft.name = crate::locale::text(
                                format!("{} copy", snapshot.profile.name),
                            )
                            .to_string();
                            draft.sort_order = panel
                                .local_hosts
                                .rows
                                .iter()
                                .map(|row| row.profile.sort_order)
                                .max()
                                .map_or(0, |order| order.saturating_add(1));
                            None
                        };
                        let editor =
                            panel.make_local_host_editor(draft, revision, mode, window, cx);
                        if let Some(previous_editor) = panel.local_hosts.editor.as_ref() {
                            previous_editor.env.update(cx, |state, cx| {
                                state.set_value(String::new(), window, cx);
                            });
                        }
                        panel.invalidate_host_file_picker();
                        panel.local_hosts.editor = Some(editor);
                        panel.active_editor_kind = Some(ConnectionsEditorKind::Local);
                        panel.refresh_local_shell_candidates(cx);
                        panel.local_hosts.selected_id = Some(snapshot.profile.id.clone());
                        let mut visible_snapshot = snapshot;
                        visible_snapshot.profile.env.clear();
                        panel.local_hosts.selected = Some(visible_snapshot.clone());
                        upsert_profile(&mut panel.local_hosts.rows, visible_snapshot);
                        panel.status = None;
                    }
                    Ok(None) => {
                        let error = crate::locale::text(
                            "The local host no longer exists. Refreshing the list.",
                        )
                        .to_string();
                        panel.local_hosts.editor_load_error = Some(error.clone());
                        panel.status = Some(error);
                    }
                    Err(error) => {
                        let message = super::panel::localized_error(&error);
                        panel.local_hosts.editor_load_error = Some(message.clone());
                        panel.status = Some(message);
                    }
                }
                panel.local_hosts.status = panel.status.clone();
                cx.notify();
            });
        })
        .detach();
    }

    fn load_local_host_selection(&mut self, profile_id: Option<String>, cx: &mut Context<Self>) {
        let Some(profile_id) = profile_id else {
            self.local_hosts.selected_id = None;
            self.local_hosts.selected = None;
            self.local_hosts.pending_delete = None;
            cx.notify();
            return;
        };
        let service = self.hosts.clone();
        self.local_hosts.generation = self.local_hosts.generation.wrapping_add(1);
        let generation = self.local_hosts.generation;
        let executor = self.executor.clone();
        self.local_hosts.loading = true;
        self.local_hosts.selected_id = Some(profile_id.clone());
        self.local_hosts.selected = None;
        self.local_hosts.pending_delete = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let id = local_host_id(&profile_id)?;
                    Ok(service
                        .load_local_host(&id)
                        .await?
                        .map(|host| local_host_projection(host, BTreeMap::new())))
                })
                .await;
            let _ = this.update_in(cx, |panel, _window, cx| {
                if panel.local_hosts.generation != generation {
                    return;
                }
                panel.local_hosts.loading = false;
                match result {
                    Ok(Some(snapshot)) => {
                        panel.local_hosts.selected_id = Some(snapshot.profile.id.clone());
                        panel.local_hosts.selected = Some(snapshot.clone());
                        upsert_profile(&mut panel.local_hosts.rows, snapshot);
                        panel.status = None;
                    }
                    Ok(None) => {
                        panel.local_hosts.selected_id = None;
                        panel.local_hosts.selected = None;
                        panel.status = Some(
                            crate::locale::text(
                                "The local host no longer exists. Refreshing the list.",
                            )
                            .to_string(),
                        );
                        panel.reload_local_hosts(cx);
                    }
                    Err(error) => panel.status = Some(super::panel::localized_error(&error)),
                }
                panel.local_hosts.status = panel.status.clone();
                cx.notify();
            });
        })
        .detach();
    }

    fn make_local_host_editor(
        &mut self,
        draft: ProfileDraft,
        revision: Option<ConfigRevision>,
        mode: LocalHostEditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> LocalHostEditor {
        self.cancel_local_host_background_requests();
        self.local_hosts.editor_generation = self.local_hosts.editor_generation.wrapping_add(1);
        let generation = self.local_hosts.editor_generation;
        let profile_id = draft
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let draft = ProfileDraft {
            id: Some(profile_id.clone()),
            ..draft
        };
        let baseline = LocalHostInputBaseline {
            name: draft.name.clone(),
            shell: draft.shell.clone(),
            cwd: draft.cwd.clone().unwrap_or_default(),
            args: format_list(&draft.args, ListSeparator::Lines),
            env: format_environment(&draft.env),
            group_id: draft.sidebar_group_id.clone(),
            icon: draft.icon.clone(),
        };
        let name = create_input(
            window,
            cx,
            crate::locale::text("Local host name"),
            &draft.name,
            false,
        );
        let shell = create_input(
            window,
            cx,
            crate::locale::text("Shell program path"),
            &draft.shell,
            false,
        );
        let cwd = create_input(
            window,
            cx,
            crate::locale::text("Default working directory (optional)"),
            draft.cwd.as_deref().unwrap_or_default(),
            false,
        );
        let args = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text("One argument per line"))
                .auto_grow(2, 5)
        });
        args.update(cx, |state, cx| {
            state.set_value(baseline.args.clone(), window, cx)
        });
        let env = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text("One KEY=VALUE per line"))
                .auto_grow(2, 5)
        });
        env.update(cx, |state, cx| {
            state.set_value(baseline.env.clone(), window, cx)
        });
        let group_select = cx.new(|cx| {
            SelectState::new(
                local_host_group_options(&self.groups, draft.sidebar_group_id.as_deref()),
                None,
                window,
                cx,
            )
        });
        group_select.update(cx, |state, cx| {
            state.set_selected_value(&draft.sidebar_group_id, window, cx)
        });
        let group_subscription = cx.subscribe(
            &group_select,
            move |panel, _, event: &SelectEvent<Vec<LocalHostGroupOption>>, cx| {
                if let SelectEvent::Confirm(Some(group_id)) = event
                    && panel.local_hosts.editor_generation == generation
                {
                    if let Some(editor) = panel.local_hosts.editor.as_mut() {
                        editor.group_id = group_id.clone();
                        editor.validation_issue = None;
                        editor.validation_field = None;
                    }
                    panel.refresh_local_host_dirty(cx);
                }
            },
        );
        let icon_select = icon_select(
            draft.icon.as_ref(),
            crate::locale::text("Default for the connection type"),
            window,
            cx,
        );
        let icon_subscription = cx.subscribe(
            &icon_select,
            move |panel, _, event: &HostIconSelectEvent, cx| {
                if let SelectEvent::Confirm(Some(icon)) = event
                    && panel.local_hosts.editor_generation == generation
                {
                    if let Some(editor) = panel.local_hosts.editor.as_mut() {
                        editor.icon = icon.clone();
                    }
                    panel.refresh_local_host_dirty(cx);
                }
            },
        );
        let input_subscriptions = vec![
            subscribe_local_host_input(&name, generation, LocalHostInputField::Name, cx),
            subscribe_local_host_input(&shell, generation, LocalHostInputField::Shell, cx),
            subscribe_local_host_input(&cwd, generation, LocalHostInputField::Cwd, cx),
            subscribe_local_host_textarea(&args, generation, LocalHostInputField::Args, cx),
            subscribe_local_host_textarea(&env, generation, LocalHostInputField::Env, cx),
        ];
        LocalHostEditor {
            profile_id,
            mode,
            section: LocalHostEditorSection::Properties,
            scroll_handle: ScrollHandle::new(),
            revision,
            name,
            group_select,
            shell,
            cwd,
            args,
            env,
            group_id: draft.sidebar_group_id,
            icon: draft.icon,
            icon_select,
            dirty: false,
            validation_issue: None,
            validation_field: None,
            external_conflict: false,
            baseline,
            sort_order: draft.sort_order,
            _group_subscription: group_subscription,
            _icon_subscription: icon_subscription,
            _input_subscriptions: input_subscriptions,
        }
    }

    fn refresh_local_host_dirty(&mut self, cx: &mut Context<Self>) {
        let dirty = self
            .local_hosts
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx));
        if let Some(editor) = self.local_hosts.editor.as_mut() {
            editor.dirty = dirty;
            editor.validation_issue = None;
            editor.validation_field = None;
        }
        cx.notify();
    }
}

#[derive(Clone, Copy)]
enum LocalHostInputField {
    Name,
    Shell,
    Cwd,
    Args,
    Env,
}

fn subscribe_local_host_input(
    input: &Entity<InputState>,
    generation: u64,
    _field: LocalHostInputField,
    cx: &mut Context<ConnectionsPanel>,
) -> Subscription {
    cx.subscribe(input, move |panel, _, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change)
            && panel.local_hosts.editor_generation == generation
            && !panel.local_hosts.mutation_blocked()
        {
            panel.refresh_local_host_dirty(cx);
        }
    })
}

fn subscribe_local_host_textarea(
    input: &Entity<TextareaState>,
    generation: u64,
    _field: LocalHostInputField,
    cx: &mut Context<ConnectionsPanel>,
) -> Subscription {
    cx.subscribe(input, move |panel, _, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change)
            && panel.local_hosts.editor_generation == generation
            && !panel.local_hosts.mutation_blocked()
        {
            panel.refresh_local_host_dirty(cx);
        }
    })
}

fn profile_to_draft(profile: &TerminalProfile) -> ProfileDraft {
    ProfileDraft {
        icon: profile.icon.clone(),
        id: Some(profile.id.clone()),
        name: profile.name.clone(),
        shell: profile.shell.clone(),
        args: profile.args.clone(),
        cwd: profile.cwd.clone(),
        env: profile.env.clone(),
        sidebar_group_id: profile.sidebar_group_id.clone(),
        sort_order: profile.sort_order,
    }
}

fn parse_profile_arguments(source: &str) -> Result<Vec<String>, String> {
    parse_list(source, ListSeparator::Lines).map_err(|_| {
        crate::locale::text(
            "Argument quotes are incomplete or followed by extra text. Double any quote inside an item.",
        ).to_string()
    })
}

fn parse_profile_environment(source: &str) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    let records = parse_list(source, ListSeparator::Lines).map_err(|_| {
        crate::locale::text(
            "Environment quotes are incomplete or followed by extra text. Quote the whole KEY=VALUE item.",
        ).to_string()
    })?;
    for (index, raw_line) in records.iter().enumerate() {
        if raw_line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = raw_line.split_once('=') else {
            return Err(crate::locale::text(format!(
                "Item {} must use KEY=VALUE format.",
                index + 1
            ))
            .to_string());
        };
        if key.is_empty() || key.contains('\0') || value.contains('\0') {
            return Err(crate::locale::text(format!(
                "Item {} contains an invalid environment variable name or unsupported character.",
                index + 1
            ))
            .to_string());
        }
        if values.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(crate::locale::text(format!(
                "Item {} repeats environment variable “{}”.",
                index + 1,
                key
            ))
            .to_string());
        }
    }
    Ok(values)
}

fn optional_path(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_owned())
}

fn format_environment(values: &BTreeMap<String, String>) -> String {
    let records = values
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>();
    format_list(&records, ListSeparator::Lines)
}

fn read_editor_baseline(
    editor: &LocalHostEditor,
    cx: &Context<ConnectionsPanel>,
) -> LocalHostInputBaseline {
    LocalHostInputBaseline {
        name: editor.name.read(cx).value().to_string(),
        shell: editor.shell.read(cx).value().to_string(),
        cwd: editor.cwd.read(cx).value().to_string(),
        args: editor.args.read(cx).value().to_string(),
        env: editor.env.read(cx).value().to_string(),
        group_id: editor.group_id.clone(),
        icon: editor.icon.clone(),
    }
}

type LocalHostProfileFields = (
    String,
    Vec<String>,
    Option<String>,
    BTreeMap<String, String>,
);

fn local_target_to_profile_fields(
    target: LocalSessionTarget,
) -> Result<LocalHostProfileFields, String> {
    let shell = target.program.into_string().map_err(|_| crate::locale::text(
        "The default shell contains characters that cannot be represented. Enter its path manually.",
    ).to_string())?;
    let args = target
        .args
        .into_iter()
        .map(|arg| {
            arg.into_string().map_err(|_| {
                crate::locale::text(
        "Default terminal arguments contain unrepresentable characters. Enter them manually.",
    ).to_string()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cwd = target
        .working_directory
        .map(|path| {
            path.into_os_string().into_string().map_err(|_| {
                crate::locale::text(
        "The default working directory contains unrepresentable characters. Enter it manually.",
    ).to_string()
            })
        })
        .transpose()?;
    let mut env = BTreeMap::new();
    for (key, value) in target.environment {
        let key = key.into_string().map_err(|_| {
            crate::locale::text(
                "A default environment variable name contains unrepresentable characters.",
            )
            .to_string()
        })?;
        let value = value.into_string().map_err(|_| {
            crate::locale::text(
                "A default environment variable value contains unrepresentable characters.",
            )
            .to_string()
        })?;
        env.insert(key, value);
    }
    Ok((shell, args, cwd, env))
}

fn upsert_profile(rows: &mut Vec<VersionedProfile>, row: VersionedProfile) {
    if let Some(existing) = rows
        .iter_mut()
        .find(|existing| existing.profile.id == row.profile.id)
    {
        *existing = row;
    } else {
        rows.push(row);
    }
    rows.sort_by(|left, right| {
        left.profile
            .sort_order
            .cmp(&right.profile.sort_order)
            .then_with(|| {
                left.profile
                    .name
                    .to_lowercase()
                    .cmp(&right.profile.name.to_lowercase())
            })
            .then_with(|| left.profile.id.cmp(&right.profile.id))
    });
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_local_hosts.rs"]
mod tests;
