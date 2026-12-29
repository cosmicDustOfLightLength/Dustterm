
use super::{
    LocalHostDefaultRequest, LocalHostDefaultValues, LocalHostEditorLoadIntent,
    LocalHostEditorMode, LocalHostInputBaseline, LocalHostState, LocalHostUnknownMutation,
    LocalHostValidationField, format_environment, local_host_draft, local_host_needs_save,
    local_host_projection, local_host_validation_field, local_shell_candidate_fields,
    parse_profile_arguments, parse_profile_environment, profile_to_draft,
    project_explicit_local_defaults, project_untouched_local_defaults,
};
use async_trait::async_trait;
use gpui_kit::{
    AppContext as _, Entity, KeyDownEvent, Keystroke, TestAppContext, VisualTestContext, point, px,
    size,
};
use dustterm_application::{
    AppError, AppResult, ApplicationTaskExecutor, ProfileService,
    connections::management::{
        HostDocumentRevision, HostDraft, HostGroupDeletionReceipt, HostGroupDraft,
        HostGroupSnapshot, HostManagementRepository, HostManagementService,
        LocalHostSaveRecoveryToken, ManagedHost, ManagedLocalHost,
    },
    local_shells::LocalShellCandidate,
    preferences::{
        DefaultLocalShellProvider, ProfileDraft, ProfileRepository, ProfileRevision,
        VersionedProfile,
    },
};
use dustterm_domain::identity::HostId;
use dustterm_domain::preferences::{
    ConfigRevision, ConfigurationMode, ConfigurationRecoveryState, TerminalProfile,
};
use dustterm_domain::sessions::LocalSessionTarget;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use std::{ffi::OsString, path::PathBuf};
use tokio::{
    runtime::{Builder, Runtime},
    sync::Semaphore,
};
use tokio_util::sync::CancellationToken;

use super::super::panel::ConnectionsPanel;

#[test]
fn local_host_projection_keeps_host_identity_and_explicit_environment() {
    let host = ManagedLocalHost {
        icon: None,
        id: HostId::parse("local-host").unwrap(),
        group_id: Some("team".to_owned()),
        name: "PowerShell".to_owned(),
        shell: "pwsh.exe".to_owned(),
        args: vec!["-NoLogo".to_owned()],
        cwd: Some("C:\\work".to_owned()),
        environment_ref: None,
        sort_order: 3,
        created_at: "created".to_owned(),
        updated_at: "updated".to_owned(),
        revision: ConfigRevision::from_sha256("revision".to_owned()),
        migration_origin: None,
    };
    let list_row = local_host_projection(host.clone(), BTreeMap::new());
    assert_eq!(list_row.profile.id, "local-host");
    assert_eq!(list_row.profile.sidebar_group_id.as_deref(), Some("team"));
    assert!(!list_row.profile.is_default);
    assert!(list_row.profile.env.is_empty());

    let environment = BTreeMap::from([("PASSWORD".to_owned(), "secret".to_owned())]);
    let editor_row = local_host_projection(host, environment.clone());
    let draft = local_host_draft(profile_to_draft(&editor_row.profile)).unwrap();
    assert_eq!(draft.id.as_ref().map(HostId::as_str), Some("local-host"));
    assert_eq!(draft.group_id.as_deref(), Some("team"));
    assert_eq!(draft.env, environment);
    assert_eq!(draft.args, vec!["-NoLogo"]);
}

#[test]
fn local_shell_candidate_fields_preserve_special_argv_and_reject_nulls() {
    let program = std::env::current_exe().unwrap();
    let expected_program = program
        .as_os_str()
        .to_str()
        .unwrap();
    let candidate = LocalShellCandidate::new(
        "test-shell",
        "Test shell",
        program.as_os_str().to_os_string(),
        vec![OsString::from("--login"), OsString::new()],
    )
    .unwrap();
    let fields = local_shell_candidate_fields(&candidate).unwrap();

    assert_eq!(fields.0, expected_program);
    assert_eq!(fields.1, "--login\n\"\"");
    assert_eq!(
        parse_profile_arguments(&fields.1).unwrap(),
        vec!["--login".to_owned(), String::new()]
    );

    let multiline = LocalShellCandidate::new(
        "test-shell-newline",
        "Test shell with multiline argument",
        PathBuf::from(format!("{}-shell", program.display())).into_os_string(),
        vec![OsString::from("--login\n--interactive")],
    )
    .unwrap();
    let fields = local_shell_candidate_fields(&multiline).unwrap();
    assert_eq!(
        parse_profile_arguments(&fields.1).unwrap(),
        ["--login\n--interactive"]
    );
    let empty_argument = LocalShellCandidate::new(
        "empty-arg",
        "Empty argument",
        program.clone().into_os_string(),
        vec![OsString::new()],
    )
    .unwrap();
    let fields = local_shell_candidate_fields(&empty_argument).unwrap();
    assert_eq!(parse_profile_arguments(&fields.1).unwrap(), [""]);
    let null_argument = LocalShellCandidate::new(
        "null-arg",
        "Null argument",
        program.into_os_string(),
        vec![OsString::from("bad\0arg")],
    )
    .unwrap();
    assert!(local_shell_candidate_fields(&null_argument).is_err());
}

#[test]
fn shell_candidate_selection_matches_program_and_arguments() {
    let program = std::env::current_exe().unwrap();
    let plain = LocalShellCandidate::new(
        "plain",
        "Plain",
        program.clone().into_os_string(),
        Vec::new(),
    )
    .unwrap();
    let developer = LocalShellCandidate::new(
        "developer",
        "Developer",
        program.clone().into_os_string(),
        vec![OsString::from("/k"), OsString::from("developer.cmd")],
    )
    .unwrap();
    let program = program.to_str().unwrap();
    assert!(super::local_shell_candidate_matches(&plain, program, ""));
    assert!(!super::local_shell_candidate_matches(
        &plain,
        program,
        "/k\ndeveloper.cmd"
    ));
    assert!(super::local_shell_candidate_matches(
        &developer,
        program,
        "/k\ndeveloper.cmd"
    ));
    assert!(!super::local_shell_candidate_matches(
        &developer, program, ""
    ));
}

#[test]
fn local_shell_discovery_distinguishes_empty_failure_and_cancellation() {
    let candidate = LocalShellCandidate::new(
        "test-shell",
        "Test shell",
        std::env::current_exe()
            .unwrap()
            .into_os_string(),
        Vec::new(),
    )
    .unwrap();
    let mut state = LocalHostState {
        shell_candidates: vec![candidate],
        shell_discovery_loaded: true,
        shell_discovery_loading: true,
        ..LocalHostState::default()
    };

    state.complete_shell_discovery(Err(AppError::unsupported("Test text")));
    assert!(!state.shell_discovery_loading);
    assert!(state.shell_discovery_loaded);
    assert_eq!(state.shell_candidates.len(), 1);
    assert!(state.shell_discovery_error.is_some());

    state.complete_shell_discovery(Err(AppError::cancelled("Test text 2")));
    assert!(!state.shell_discovery_loading);
    assert!(state.shell_discovery_loaded);
    assert_eq!(state.shell_candidates.len(), 1);
    assert!(state.shell_discovery_error.is_none());

    state.complete_shell_discovery(Ok(Vec::new()));
    assert!(!state.shell_discovery_loading);
    assert!(state.shell_discovery_loaded);
    assert!(state.shell_candidates.is_empty());
    assert!(state.shell_discovery_error.is_none());
}

#[test]
fn cancelling_local_shell_discovery_invalidates_the_request_and_keeps_candidates() {
    let cancellation = CancellationToken::new();
    let candidate = LocalShellCandidate::new(
        "test-shell",
        "Test shell",
        std::env::current_exe()
            .unwrap()
            .into_os_string(),
        Vec::new(),
    )
    .unwrap();
    let mut state = LocalHostState {
        shell_candidates: vec![candidate],
        shell_discovery_generation: 7,
        shell_discovery_loading: true,
        shell_discovery_cancellation: Some(cancellation.clone()),
        ..LocalHostState::default()
    };
    let generation = state.shell_discovery_generation;

    state.cancel_shell_discovery();

    assert!(cancellation.is_cancelled());
    assert_eq!(state.shell_discovery_generation, generation + 1);
    assert!(!state.shell_discovery_loading);
    assert_eq!(state.shell_candidates.len(), 1);
}

#[test]
fn explicit_zero_argument_shell_choice_rejects_a_late_default_target_projection() {
    let candidate = LocalShellCandidate::new(
        "test-bash",
        "Test Bash",
        std::env::current_exe()
            .unwrap()
            .into_os_string(),
        Vec::new(),
    )
    .unwrap();
    let (selected_shell, selected_args) =
        local_shell_candidate_fields(&candidate).unwrap();
    assert!(selected_args.is_empty());

    let original = baseline("Local", "", "", "", "");
    let selected = baseline("Local", &selected_shell, "", &selected_args, "");
    let late_defaults = LocalHostDefaultValues {
        shell: "pwsh.exe".to_owned(),
        cwd: String::new(),
        args: "-NoLogo".to_owned(),
        env: String::new(),
    };
    let projection = project_untouched_local_defaults(&original, &selected, late_defaults);
    assert!(projection.shell.is_none());
    assert!(projection.args.is_none());

    let mut state = LocalHostState {
        default_target_request: Some(LocalHostDefaultRequest {
            profile_id: None,
            explicit_override: None,
        }),
        ..LocalHostState::default()
    };
    let stale_generation = state.default_target_generation;
    state.invalidate_default_target_resolution();

    assert!(state.default_target_request.is_none());
    assert!(!state.accepts_default_target_generation(stale_generation));
}

fn baseline(name: &str, shell: &str, cwd: &str, args: &str, env: &str) -> LocalHostInputBaseline {
    LocalHostInputBaseline {
        icon: None,
        name: name.to_owned(),
        shell: shell.to_owned(),
        cwd: cwd.to_owned(),
        args: args.to_owned(),
        env: env.to_owned(),
        group_id: None,
    }
}

#[test]
fn late_default_result_only_projects_fields_unchanged_since_editor_opened() {
    let original = baseline("Local host", "", "", "", "");
    let current = baseline("Test text 3", "", "", "--login\n--noprofile", "K=custom");
    let defaults = LocalHostDefaultValues {
        shell: "pwsh.exe".to_owned(),
        cwd: "C:\\work".to_owned(),
        args: "-NoLogo\n-NoProfile".to_owned(),
        env: "K=default\nTERM=xterm-256color".to_owned(),
    };

    let projection = project_untouched_local_defaults(&original, &current, defaults);

    assert_eq!(projection.shell, None);
    assert_eq!(projection.cwd.as_deref(), Some("C:\\work"));
    assert_eq!(projection.args, None);
    assert_eq!(projection.env, None);
    assert_eq!(projection.baseline.name, original.name);
    assert_eq!(projection.baseline.shell, original.shell);
    assert_eq!(projection.baseline.cwd, "C:\\work");
    assert_eq!(projection.baseline.args, original.args);
    assert_eq!(projection.baseline.env, original.env);
    assert_ne!(current.name, original.name);
}

#[test]
fn late_profile_command_projection_keeps_program_and_arguments_together() {
    let original = baseline("Local", "", "", "", "");
    for current in [
        baseline("Local", "cmd.exe", "", "", ""),
        baseline("Local", "", "", "/k\ncustom.cmd", ""),
    ] {
        let defaults = LocalHostDefaultValues {
            shell: "pwsh.exe".to_owned(),
            cwd: "workspace".to_owned(),
            args: "-NoLogo".to_owned(),
            env: "TERM=xterm".to_owned(),
        };
        let automatic = project_untouched_local_defaults(&original, &current, defaults.clone());
        let explicit = project_explicit_local_defaults(&original, &current, defaults, &original);
        for projection in [automatic, explicit] {
            assert!(projection.shell.is_none());
            assert!(projection.args.is_none());
            assert_eq!(projection.cwd.as_deref(), Some("workspace"));
            assert_eq!(projection.env.as_deref(), Some("TERM=xterm"));
        }
    }
}

#[test]
fn untouched_default_fields_are_all_projected() {
    let original = baseline("Local", "", "", "", "");
    let projection = project_untouched_local_defaults(
        &original,
        &original,
        LocalHostDefaultValues {
            shell: "bash".to_owned(),
            cwd: "/workspace".to_owned(),
            args: "-l\n-i".to_owned(),
            env: "TERM=xterm".to_owned(),
        },
    );

    assert_eq!(projection.shell.as_deref(), Some("bash"));
    assert_eq!(projection.cwd.as_deref(), Some("/workspace"));
    assert_eq!(projection.args.as_deref(), Some("-l\n-i"));
    assert_eq!(projection.env.as_deref(), Some("TERM=xterm"));
}

#[test]
fn explicit_default_request_overrides_prior_values_and_preserves_later_edits() {
    let initial = baseline("Local", "old-shell", "old-cwd", "old-args", "OLD=1");
    let expected = baseline(
        "Local",
        "custom-shell",
        "custom-cwd",
        "custom-args",
        "CUSTOM=1",
    );
    let current = baseline(
        "Local",
        "custom-shell",
        "newer-cwd",
        "custom-args",
        "CUSTOM=1",
    );
    let defaults = LocalHostDefaultValues {
        shell: "pwsh.exe".to_owned(),
        cwd: "C:\\work".to_owned(),
        args: "-NoLogo".to_owned(),
        env: "TERM=xterm".to_owned(),
    };

    let projection = project_explicit_local_defaults(&expected, &current, defaults, &initial);

    assert_eq!(projection.shell.as_deref(), Some("pwsh.exe"));
    assert_eq!(projection.cwd, None);
    assert_eq!(projection.args.as_deref(), Some("-NoLogo"));
    assert_eq!(projection.env.as_deref(), Some("TERM=xterm"));
    assert_eq!(projection.baseline, initial);
}

#[test]
fn argument_lines_preserve_explicit_empty_arguments() {
    assert_eq!(parse_profile_arguments("").unwrap(), Vec::<String>::new());
    assert_eq!(
        parse_profile_arguments("--flag\n\nvalue").unwrap(),
        vec!["--flag".to_owned(), "".to_owned(), "value".to_owned()]
    );
    assert_eq!(parse_profile_arguments("\"\"").unwrap(), [""]);
    assert!(parse_profile_arguments("\"unfinished").is_err());
}

#[test]
fn environment_lines_split_once_and_reject_duplicate_keys() {
    let values = parse_profile_environment("TOKEN=a=b=c\n\nTERM=xterm").unwrap();
    assert_eq!(values.get("TOKEN").map(String::as_str), Some("a=b=c"));
    assert_eq!(values.get("TERM").map(String::as_str), Some("xterm"));
    assert!(parse_profile_environment("MISSING_SEPARATOR").is_err());
    assert!(parse_profile_environment("DUP=first\nDUP=second").is_err());
}

#[test]
fn environment_text_roundtrip_keeps_multiline_values_and_exact_keys() {
    let values = BTreeMap::from([
        ("TOKEN".to_owned(), "first\nEXTRA=second".to_owned()),
        (
            "OTHER".to_owned(),
            "second line\nwithout separator\r\n\"quote\"".to_owned(),
        ),
        (" spaced key ".to_owned(), r"C:\temp\new".to_owned()),
        ("line\nkey".to_owned(), String::new()),
    ]);
    assert_eq!(
        parse_profile_environment(&format_environment(&values)).unwrap(),
        values
    );
    assert!(parse_profile_environment("\"KEY=value").is_err());
    assert!(parse_profile_environment("A=ok\n\"A=second\nline\"").is_err());
    assert!(parse_profile_environment("KEY=bad\0value").is_err());
}

#[gpui_kit::test]
fn renaming_local_editor_preserves_typed_arguments_and_environment(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = local_delete_fixture(app, delayed_local_host_repository());
    for args in [
        vec![String::new()],
        vec!["-Command".to_owned(), "first\nsecond".to_owned()],
    ] {
        visual.update(|window, app| {
            panel.update(app, |panel, cx| {
                let env = BTreeMap::from([("TOKEN".to_owned(), "first\nEXTRA=second".to_owned())]);
                let draft = ProfileDraft {
                    icon: None,
                    id: Some("local-roundtrip".to_owned()),
                    name: "original".to_owned(),
                    shell: "pwsh.exe".to_owned(),
                    args: args.clone(),
                    cwd: None,
                    env: env.clone(),
                    sidebar_group_id: None,
                    sort_order: 0,
                };
                let editor = panel.make_local_host_editor(
                    draft,
                    Some(ConfigRevision::from_sha256("saved".to_owned())),
                    LocalHostEditorMode::Edit,
                    window,
                    cx,
                );
                editor
                    .name
                    .update(cx, |input, cx| input.replace_all("renamed", window, cx));
                let submitted = editor.draft(cx).unwrap();
                assert_eq!(submitted.name, "renamed");
                assert_eq!(submitted.args, args);
                assert_eq!(submitted.env, env);
            })
        });
    }
}

#[gpui_kit::test]
fn local_list_syntax_errors_focus_their_own_field(app: &mut TestAppContext) {
    use super::super::panel::ConnectionsEditorKind;
    let (_runtime, panel, visual) = local_delete_fixture(app, delayed_local_host_repository());
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.activate_local_host_editor(window, cx);
            assert_eq!(panel.active_editor_kind, Some(ConnectionsEditorKind::Local));
            for field in [
                LocalHostValidationField::Arguments,
                LocalHostValidationField::Environment,
            ] {
                let editor = panel.local_hosts.editor.as_ref().unwrap();
                editor
                    .args
                    .update(cx, |input, cx| input.set_value("", window, cx));
                editor
                    .env
                    .update(cx, |input, cx| input.set_value("", window, cx));
                let input = if field == LocalHostValidationField::Arguments {
                    &editor.args
                } else {
                    &editor.env
                };
                input.update(cx, |input, cx| input.set_value("\"unfinished", window, cx));
                panel.save_local_host(window, cx);
                assert!(!panel.local_hosts.saving);
                assert_eq!(
                    panel.local_hosts.editor.as_ref().unwrap().validation_field,
                    Some(field)
                );
            }
        })
    });
}

#[test]
fn local_profile_validation_targets_properties_or_terminal_fields() {
    assert_eq!(
        local_host_validation_field("The profile name is empty or too long", "", ""),
        Some(LocalHostValidationField::Name),
    );
    assert_eq!(
        local_host_validation_field("The profile shell path is empty or too long", "", ""),
        Some(LocalHostValidationField::Shell),
    );
    assert_eq!(
        local_host_validation_field("Profile arguments or environment variables exceed the limit", "-NoLogo", ""),
        Some(LocalHostValidationField::Environment),
    );
    assert_eq!(
        local_host_validation_field(
            "Profile arguments or environment variables exceed the limit",
            &"x".repeat(16 * 1024 + 1),
            "",
        ),
        Some(LocalHostValidationField::Arguments),
    );
    assert_eq!(
        local_host_validation_field("Profile arguments or environment variables exceed the limit", "", &"x".repeat(4097)),
        Some(LocalHostValidationField::WorkingDirectory),
    );
    assert_eq!(
        local_host_validation_field("unmapped profile error", "", ""),
        None,
    );
}

#[test]
fn create_and_duplicate_need_save_without_raw_edits_but_clean_edit_does_not() {
    let revision = ConfigRevision::from_sha256("revision".to_owned());

    assert!(local_host_needs_save(None, false));
    assert!(local_host_needs_save(None, true));
    assert!(!local_host_needs_save(Some(&revision), false));
    assert!(local_host_needs_save(Some(&revision), true));
}

#[test]
fn local_host_validation_focuses_the_failed_field() {
    assert_eq!(
        local_host_validation_field("The local host name is empty or too long", "", ""),
        Some(LocalHostValidationField::Name),
    );
    assert_eq!(
        local_host_validation_field("The local host shell path is empty or too long", "", ""),
        Some(LocalHostValidationField::Shell),
    );
    assert_eq!(
        local_host_validation_field("The local host environment variables exceed the limit", "", ""),
        Some(LocalHostValidationField::Environment),
    );
    assert_eq!(
        local_host_validation_field("The local host arguments or working directory exceed the limit", "", &"x".repeat(4097)),
        Some(LocalHostValidationField::WorkingDirectory),
    );
}

#[test]
fn mutation_gate_blocks_each_in_flight_or_unresolved_operation() {
    let mut state = LocalHostState::default();
    assert!(!state.mutation_blocked());

    state.saving = true;
    assert!(state.mutation_blocked());
    state.saving = false;

    state.save_outcome_unknown = true;
    assert!(state.mutation_blocked());
    state.save_outcome_unknown = false;

    state.cleanup_pending = true;
    assert!(state.mutation_blocked());
    state.cleanup_pending = false;

    state.delete_checking = true;
    assert!(state.mutation_blocked());
    state.delete_checking = false;

    state.readback_in_progress = true;
    assert!(state.mutation_blocked());
}

#[test]
fn cancelled_editor_load_rejects_its_late_readback() {
    let mut state = LocalHostState {
        editor_load_generation: 7,
        editor_load_pending: true,
        editor_load_intent: Some(LocalHostEditorLoadIntent {
            profile_id: "host-a".to_owned(),
            mode: LocalHostEditorMode::Edit,
            generation: 7,
        }),
        ..LocalHostState::default()
    };
    assert!(state.accepts_editor_load("host-a", LocalHostEditorMode::Edit, 7));
    assert!(state.can_cancel_editor_load());
    assert!(state.mutation_blocked());

    state.cancel_editor_load();

    assert!(!state.editor_load_pending);
    assert!(state.editor_load_intent.is_none());
    assert!(!state.accepts_editor_load("host-a", LocalHostEditorMode::Edit, 7));
    assert!(!state.can_cancel_editor_load());
    assert!(!state.mutation_blocked());

    let owner = LocalHostUnknownMutation::Save {
        profile_id: "host-b".to_owned(),
    };
    state.save_outcome_unknown = true;
    state.unknown_mutation = Some(owner.clone());
    state.cancel_editor_load();
    assert!(state.save_outcome_unknown);
    assert_eq!(state.unknown_mutation, Some(owner));
}

#[test]
fn explicit_readback_invalidates_old_result_and_rejects_watcher_refresh() {
    let mut state = LocalHostState::default();
    let owner = LocalHostUnknownMutation::Save {
        profile_id: "host-a".to_owned(),
    };
    state.save_outcome_unknown = true;
    state.unknown_mutation = Some(owner.clone());
    state.unknown_target_missing = true;

    let generation = state.begin_list_load(true).unwrap();
    assert!(!state.unknown_target_missing);
    assert!(state.unknown_readback.is_none());
    assert!(state.loading);
    assert!(state.readback_in_progress);
    assert_eq!(state.begin_list_load(false), None);
    assert_eq!(state.begin_list_load(true), None);
    assert_eq!(state.generation, generation);
    assert!(state.save_outcome_unknown);
    assert_eq!(state.unknown_mutation, Some(owner));
}

struct DelayedLocalHosts {
    host: Mutex<Option<ManagedLocalHost>>,
    read_gate: Mutex<Option<Arc<Semaphore>>>,
    list_gate: Mutex<Option<Arc<Semaphore>>>,
    reads_started: AtomicUsize,
    lists_started: AtomicUsize,
    deleted_revisions: Mutex<Vec<ConfigRevision>>,
    recovery: Mutex<Option<LocalHostSaveRecoveryToken>>,
    recoveries_started: AtomicUsize,
    recoveries_finished: AtomicUsize,
}

#[async_trait]
impl HostManagementRepository for DelayedLocalHosts {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        Ok(())
    }
    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        Ok(Vec::new())
    }
    async fn load_host(&self, _: &HostId) -> AppResult<Option<ManagedHost>> {
        Ok(None)
    }
    async fn list_local_hosts(&self) -> AppResult<Vec<ManagedLocalHost>> {
        let snapshot = self.host.lock().unwrap().clone().into_iter().collect();
        let gate = self.list_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            self.lists_started.fetch_add(1, Ordering::SeqCst);
            gate.acquire().await.unwrap().forget();
        }
        Ok(snapshot)
    }
    async fn load_local_host(&self, id: &HostId) -> AppResult<Option<ManagedLocalHost>> {
        let snapshot = self
            .host
            .lock()
            .unwrap()
            .clone()
            .filter(|host| &host.id == id);
        let gate = self.read_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            self.reads_started.fetch_add(1, Ordering::SeqCst);
            gate.acquire().await.unwrap().forget();
        }
        Ok(snapshot)
    }
    async fn delete_local_host(
        &self,
        id: &HostId,
        revision: &ConfigRevision,
    ) -> AppResult<ManagedLocalHost> {
        let recovery = self.recovery.lock().unwrap();
        if !recovery.as_ref().is_some_and(|token| {
            token.host_id() == id && token.baseline_revision() == Some(revision)
        }) {
            return Err(AppError::conflict("test recovery target mismatch"));
        }
        drop(recovery);
        let mut host = self.host.lock().unwrap();
        let current = host
            .as_ref()
            .filter(|host| &host.id == id)
            .ok_or_else(|| AppError::not_found("test host missing"))?;
        if &current.revision != revision {
            return Err(AppError::conflict("test revision changed"));
        }
        self.deleted_revisions
            .lock()
            .unwrap()
            .push(revision.clone());
        Ok(host.take().unwrap())
    }
    async fn begin_local_host_recovery(&self, token: &LocalHostSaveRecoveryToken) -> AppResult<()> {
        let mut recovery = self.recovery.lock().unwrap();
        if recovery.is_some() {
            return Err(AppError::conflict("test recovery already pending"));
        }
        *recovery = Some(token.clone());
        self.recoveries_started.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn pending_local_host_recovery(&self) -> AppResult<Option<LocalHostSaveRecoveryToken>> {
        Ok(self.recovery.lock().unwrap().clone())
    }
    async fn finish_local_host_recovery(
        &self,
        token: &LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        let mut recovery = self.recovery.lock().unwrap();
        match recovery.as_ref() {
            Some(current) if current != token => {
                Err(AppError::conflict("test recovery identity mismatch"))
            }
            Some(_) => {
                *recovery = None;
                self.recoveries_finished.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            None => Ok(()),
        }
    }
    async fn save_host(
        &self,
        _: HostId,
        _: HostDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        Err(AppError::unsupported("test"))
    }
    async fn delete_host(&self, _: &HostId, _: &ConfigRevision) -> AppResult<ManagedHost> {
        Err(AppError::unsupported("test"))
    }
    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        Ok(HostGroupSnapshot {
            groups: Vec::new(),
            revision: None,
        })
    }
    async fn save_group(
        &self,
        _: HostGroupDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        Err(AppError::unsupported("test"))
    }
    async fn delete_group_and_reassign(
        &self,
        _: String,
        _: Option<String>,
        _: ConfigRevision,
        _: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        Err(AppError::unsupported("test"))
    }
}

struct EmptyLocalProfiles;

#[async_trait]
impl ProfileRepository for EmptyLocalProfiles {
    async fn list_profiles(&self) -> AppResult<Vec<TerminalProfile>> {
        Ok(Vec::new())
    }
    async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
        Ok(Vec::new())
    }
    async fn get_profile(&self, _: &str) -> AppResult<Option<VersionedProfile>> {
        Ok(None)
    }
    async fn save_profile(
        &self,
        _: ProfileDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        Err(AppError::unsupported("test"))
    }
    async fn delete_profile(&self, _: &str, _: ConfigRevision) -> AppResult<bool> {
        Err(AppError::unsupported("test"))
    }
    async fn set_default_profile(
        &self,
        _: &str,
        _: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        Err(AppError::unsupported("test"))
    }
}

struct NoLocalShell;

impl DefaultLocalShellProvider for NoLocalShell {
    fn resolve_default(&self) -> AppResult<LocalSessionTarget> {
        Err(AppError::unsupported("test"))
    }
}

fn delayed_local_host_repository() -> Arc<DelayedLocalHosts> {
    Arc::new(DelayedLocalHosts {
        host: Mutex::new(Some(ManagedLocalHost {
            icon: None,
            id: HostId::parse("local-delete-test").unwrap(),
            group_id: None,
            name: "Original".into(),
            shell: "test-shell".into(),
            args: Vec::new(),
            cwd: None,
            environment_ref: None,
            sort_order: 0,
            created_at: "created".into(),
            updated_at: "updated".into(),
            revision: ConfigRevision::from_sha256("1".repeat(64)),
            migration_origin: None,
        })),
        read_gate: Mutex::new(None),
        list_gate: Mutex::new(None),
        reads_started: AtomicUsize::new(0),
        lists_started: AtomicUsize::new(0),
        deleted_revisions: Mutex::new(Vec::new()),
        recovery: Mutex::new(None),
        recoveries_started: AtomicUsize::new(0),
        recoveries_finished: AtomicUsize::new(0),
    })
}

fn local_delete_fixture(
    app: &mut TestAppContext,
    repository: Arc<DelayedLocalHosts>,
) -> (Runtime, Entity<ConnectionsPanel>, &mut VisualTestContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let hosts = HostManagementService::new(repository);
    let profiles = ProfileService::new(Arc::new(EmptyLocalProfiles), Arc::new(NoLocalShell));
    app.update(crate::init);
    let mounted = Rc::new(RefCell::new(None));
    let slot = mounted.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let panel = cx.new(|cx| {
            ConnectionsPanel::new(
                hosts,
                executor,
                ConfigurationRecoveryState {
                    mode: ConfigurationMode::ReadWrite,
                    issues: Vec::new(),
                },
                window,
                cx,
            )
            .with_profiles(profiles, cx)
        });
        *slot.borrow_mut() = Some(panel.clone());
        gpui_kit::base::Root::new(panel, window, cx)
    });
    let panel = mounted.borrow_mut().take().unwrap();
    pump_local_delete(&runtime, visual);
    (runtime, panel, visual)
}

fn pump_local_delete(runtime: &Runtime, visual: &mut VisualTestContext) {
    for _ in 0..12 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
    visual.run_until_parked();
}

fn local_delete_confirm_clickable(visual: &mut VisualTestContext) -> bool {
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let id = gpui_kit::ElementId::from("connections-delete-local-host-confirm");
        let button =
            gpui_kit::base::test_support::find(window, &[], &id).unwrap();
        assert_eq!(button.role(), Some(gpui_kit::Role::Button));
        button.disabled() != Some(true)
    })
}

#[gpui_kit::test]
fn local_delete_check_survives_watcher_reload_and_confirms_latest_revision(
    app: &mut TestAppContext,
) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository.clone());
    let latest_revision = ConfigRevision::from_sha256("2".repeat(64));
    {
        let mut host = repository.host.lock().unwrap();
        let host = host.as_mut().unwrap();
        host.name = "Current".into();
        host.revision = latest_revision.clone();
    }
    let gate = Arc::new(Semaphore::new(0));
    *repository.read_gate.lock().unwrap() = Some(gate.clone());
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert_eq!(repository.reads_started.load(Ordering::SeqCst), 1);
    assert!(visual.update(|_, app| panel.read(app).local_hosts.delete_checking));

    visual.update(|_, app| panel.update(app, |panel, cx| panel.reload_local_hosts(cx)));
    pump_local_delete(&runtime, visual);
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(state.delete_checking);
        assert!(!state.loading);
        assert_eq!(state.rows[0].revision, latest_revision);
    });

    gate.add_permits(1);
    pump_local_delete(&runtime, visual);
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(!state.delete_checking);
        let pending = state.pending_delete.as_ref().unwrap();
        assert_eq!(pending.profile.name, "Current");
        assert_eq!(pending.revision, latest_revision);
    });
    visual.update(|_, app| panel.update(app, |panel, cx| panel.cancel_delete_local_host(cx)));
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
    assert!(visual.update(|_, app| panel.read(app).local_hosts.pending_delete.is_none()));

    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert_eq!(
        visual.update(|_, app| panel
            .read(app)
            .local_hosts
            .pending_delete
            .as_ref()
            .map(|host| host.revision.clone())),
        Some(latest_revision.clone())
    );
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(!state.loading);
        assert!(!state.mutation_blocked());
    });
    assert!(local_delete_confirm_clickable(visual));
    visual.update(|_, app| panel.update(app, |panel, cx| panel.confirm_delete_local_host(cx)));
    pump_local_delete(&runtime, visual);
    assert_eq!(
        *repository.deleted_revisions.lock().unwrap(),
        vec![latest_revision]
    );
    assert!(repository.host.lock().unwrap().is_none());
    assert_eq!(repository.recoveries_started.load(Ordering::SeqCst), 1);
    assert_eq!(repository.recoveries_finished.load(Ordering::SeqCst), 1);
    assert!(repository.recovery.lock().unwrap().is_none());
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(!state.loading && !state.delete_checking && !state.saving);
        assert!(!state.cleanup_pending);
        assert!(state.pending_delete.is_none());
        assert!(state.rows.is_empty());
        assert!(!state.mutation_blocked());
    });
}

#[gpui_kit::test]
fn local_delete_check_preserves_inflight_list_completion(app: &mut TestAppContext) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository.clone());
    let gate = Arc::new(Semaphore::new(0));
    *repository.list_gate.lock().unwrap() = Some(gate.clone());
    visual.update(|_, app| panel.update(app, |panel, cx| panel.reload_local_hosts(cx)));
    pump_local_delete(&runtime, visual);
    assert_eq!(repository.lists_started.load(Ordering::SeqCst), 1);
    assert!(visual.update(|_, app| panel.read(app).local_hosts.loading));

    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(!state.delete_checking);
        assert!(state.pending_delete.is_some());
        assert!(state.loading);
    });
    assert!(!local_delete_confirm_clickable(visual));
    visual.update(|_, app| panel.update(app, |panel, cx| panel.confirm_delete_local_host(cx)));
    pump_local_delete(&runtime, visual);
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(state.loading && !state.saving);
        assert!(state.pending_delete.is_some());
    });
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
    gate.add_permits(1);
    pump_local_delete(&runtime, visual);
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(!state.loading && !state.delete_checking);
        assert!(state.pending_delete.is_some());
    });
    assert!(local_delete_confirm_clickable(visual));
    visual.update(|_, app| panel.update(app, |panel, cx| panel.cancel_delete_local_host(cx)));
    assert!(!visual.update(|_, app| panel.read(app).local_hosts.mutation_blocked()));
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn local_delete_confirmation_allows_cancel_when_cleanup_is_pending(app: &mut TestAppContext) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository.clone());
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert!(visual.update(|_, app| panel.read(app).local_hosts.pending_delete.is_some()));

    visual.update(|_, app| {
        panel.update(app, |panel, cx| {
            panel.local_hosts.saving = true;
            panel.cancel_delete_local_host(cx);
            assert!(panel.local_hosts.pending_delete.is_some());
            panel.local_hosts.saving = false;
            panel.local_hosts.save_outcome_unknown = true;
            panel.cancel_delete_local_host(cx);
            assert!(panel.local_hosts.pending_delete.is_some());
            panel.local_hosts.save_outcome_unknown = false;
            panel.local_hosts.cleanup_pending = true;
            cx.notify();
        });
    });
    assert!(!local_delete_confirm_clickable(visual));
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let id = gpui_kit::ElementId::from("connections-delete-local-host-cancel");
        let cancel = gpui_kit::base::test_support::find(window, &[], &id).unwrap();
        assert!(cancel.disabled() != Some(true));
    });
    visual.update(|_, app| panel.update(app, |panel, cx| panel.confirm_delete_local_host(cx)));
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
    visual.update(|_, app| panel.update(app, |panel, cx| panel.cancel_delete_local_host(cx)));
    visual.update(|window, app| {
        let state = &panel.read(app).local_hosts;
        assert!(state.pending_delete.is_none());
        assert!(state.cleanup_pending);
        window.draw(app).clear(app);
        let id = gpui_kit::ElementId::from("connections-review-local-host-unknown-banner");
        let review = gpui_kit::base::test_support::find(window, &[], &id)
            .unwrap();
        assert!(review.disabled() != Some(true));
    });
}

#[gpui_kit::test]
fn local_delete_confirmation_is_a_bounded_centered_overlay(app: &mut TestAppContext) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert!(visual.update(|_, app| panel.read(app).local_hosts.pending_delete.is_some()));
    visual.update(|window, app| {
        window.draw(app).clear(app);
    });

    let overlay = visual
        .debug_bounds("connections-delete-local-host-overlay-bounds")
        .unwrap();
    let card = visual
        .debug_bounds("rr-connections-delete-local-host-card")
        .unwrap();
    assert!(overlay.size.width >= px(1279.));
    assert!(overlay.size.height >= px(799.));
    assert!(
        card.size.width <= px(520.),
    );
    assert!(
        card.size.height < overlay.size.height * 0.5,
    );
    assert!(
        (card.center().x - overlay.center().x).abs() <= px(1.),
    );
    assert!(
        (card.center().y - overlay.center().y).abs() <= px(1.),
    );
}

#[gpui_kit::test]
fn local_delete_confirmation_dismisses_from_scrim_click(app: &mut TestAppContext) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository.clone());
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert!(visual.update(|_, app| panel.read(app).local_hosts.pending_delete.is_some()));
    visual.update(|window, app| {
        window.draw(app).clear(app);
    });
    let overlay = visual
        .debug_bounds("connections-delete-local-host-overlay-bounds")
        .unwrap();
    visual.simulate_click(
        point(overlay.origin.x + px(6.), overlay.origin.y + px(6.)),
        Default::default(),
    );
    visual.update(|window, app| {
        window.draw(app).clear(app);
    });
    assert!(
        visual.update(|_, app| panel.read(app).local_hosts.pending_delete.is_none()),
    );
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn escape_cancels_pending_delete_confirmation(app: &mut TestAppContext) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository.clone());
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert!(visual.update(|_, app| panel.read(app).local_hosts.pending_delete.is_some()));
    visual.update(|window, app| {
        let event = KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Default::default(),
                key: "escape".to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };
        panel.update(app, |panel, cx| {
            panel.handle_confirmation_escape(&event, window, cx)
        });
    });
    assert!(
        !visual.update(|_, app| panel.read(app).has_pending_deletion_confirmation()),
    );
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn cancelled_local_delete_check_rejects_late_receipt(app: &mut TestAppContext) {
    let repository = delayed_local_host_repository();
    let (runtime, panel, visual) = local_delete_fixture(app, repository.clone());
    let gate = Arc::new(Semaphore::new(0));
    *repository.read_gate.lock().unwrap() = Some(gate.clone());
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    assert_eq!(repository.reads_started.load(Ordering::SeqCst), 1);
    visual.update(|_, app| panel.update(app, |panel, cx| panel.cancel_delete_local_host(cx)));
    assert!(!visual.update(|_, app| panel.read(app).local_hosts.mutation_blocked()));

    let latest = ConfigRevision::from_sha256("2".repeat(64));
    repository.host.lock().unwrap().as_mut().unwrap().revision = latest.clone();
    visual.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.request_delete_local_host("local-delete-test".into(), window, cx);
        })
    });
    pump_local_delete(&runtime, visual);
    gate.add_permits(1);
    pump_local_delete(&runtime, visual);
    visual.update(|_, app| {
        let state = &panel.read(app).local_hosts;
        assert!(!state.delete_checking && !state.loading);
        assert_eq!(state.pending_delete.as_ref().unwrap().revision, latest);
    });
    visual.update(|_, app| panel.update(app, |panel, cx| panel.cancel_delete_local_host(cx)));
    assert!(repository.deleted_revisions.lock().unwrap().is_empty());
}
