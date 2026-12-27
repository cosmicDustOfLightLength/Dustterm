
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use dustterm_application::sessions::UiSessionBinding;
use dustterm_application::{AppError, ApplicationTaskExecutor};
use dustterm_domain::{
    commands::{
        SnippetCatalogItem, SnippetCatalogOrigin, SnippetDefaultAction, SnippetDefinition,
        SnippetRisk, SnippetScope, SnippetVariable, SnippetVariableKind,
        SnippetVariableRenderStrategy,
    },
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};

use super::snippet_definition_from_catalog;
use super::snippet_fill::{
    TerminalFillAction, TerminalFillState, record_snippet_usage_best_effort,
    render_snippet_preview_command, validate_snippet_variable_value,
};

#[derive(Clone, Default)]
struct SnippetUsageRuntimeEvidence {
    service_builder_has_tokio_runtime: bool,
    service_has_tokio_runtime: bool,
    blocking_result: Option<u8>,
}

#[test]
fn catalog_projection_preserves_derived_identity_independently_of_source_metadata() {
    for derived_from in [None, Some("builtin-original".to_owned())] {
        let item = SnippetCatalogItem {
            id: "docker-resource-usage".to_owned(),
            origin: SnippetCatalogOrigin::Builtin,
            title: "Docker resources".to_owned(),
            description: "Test text".to_owned(),
            template: "docker stats --no-stream".to_owned(),
            category: "container".to_owned(),
            pack: "docker".to_owned(),
            tags: Vec::new(),
            scope: SnippetScope::Any,
            platforms: vec!["linux".to_owned()],
            shells: Vec::new(),
            capabilities: Vec::new(),
            risk: SnippetRisk::Unknown,
            sensitive: false,
            duration: "short".to_owned(),
            default_action: SnippetDefaultAction::Insert,
            variables: Vec::new(),
            context_bindings: Vec::new(),
            derived_from: derived_from.clone(),
            catalog_version: Some("2".to_owned()),
            command_spec: None,
            owner: None,
            tested_version: None,
            source_name: Some("Docker documentation".to_owned()),
            source_url: Some(
                "https://docs.docker.com/reference/cli/docker/container/stats/".to_owned(),
            ),
            deprecated: false,
            favorite: false,
            use_count: 0,
            last_used_at_unix_ms: None,
            sort_order: 0,
            updated_at: String::new(),
        };
        let projected = snippet_definition_from_catalog(item);
        assert_eq!(projected.derived_from, derived_from);
    }
}

#[test]
fn unknown_send_result_keeps_original_target_and_blocks_replay_until_review() {
    let binding = UiSessionBinding {
        session_id: SessionId::parse("session-main").expect("valid session id"),
        owner: SessionOwner::Ui {
            tab_id: TabId::parse("tab-main").expect("valid tab id"),
            pane_id: PaneId::parse("pane-main").expect("valid pane id"),
        },
        session_generation: 8,
    };
    let mut state = TerminalFillState {
        unknown_target: Some(binding.clone()),
        ..Default::default()
    };

    assert!(state.blocks_new_send());
    assert!(state.should_show_feedback_bar());
    assert_eq!(state.unknown_target.as_ref(), Some(&binding));

    state.unknown_target = None;
    assert!(!state.blocks_new_send());
    assert!(!state.should_show_feedback_bar());
}

#[test]
fn active_send_blocks_a_second_submission_and_guards_generation_release() {
    let mut state = TerminalFillState::default();
    let first_token = state.begin(1, TerminalFillAction::Fill);
    assert!(state.blocks_new_send());
    assert!(state.is_in_flight_action(TerminalFillAction::Fill));
    assert!(!state.is_in_flight_action(TerminalFillAction::Run));
    assert!(!state.should_show_feedback_bar());

    assert!(!state.mark_slow(99));
    assert!(state.mark_slow(1));
    assert!(state.should_show_feedback_bar());

    first_token.cancel();
    let _second_token = state.begin(2, TerminalFillAction::Run);
    assert!(!state.finish(1));
    assert!(state.blocks_new_send());
    assert!(state.is_in_flight_action(TerminalFillAction::Run));
    assert!(!state.should_show_feedback_bar());

    assert!(state.finish(2));
    assert!(!state.blocks_new_send());
    assert!(!state.is_in_flight_action(TerminalFillAction::Run));
}

#[test]
fn snippet_variable_validation_blocks_missing_required_and_invalid_values() {
    let port_var = SnippetVariable {
        name: "port".to_owned(),
        label: "Port".to_owned(),
        description: String::new(),
        kind: SnippetVariableKind::Port,
        required: true,
        default_value: None,
        suggestions: Vec::new(),
        validation: None,
        render_strategy: SnippetVariableRenderStrategy::ValidatedRaw,
        sensitive: false,
    };
    assert!(validate_snippet_variable_value(&port_var, "").is_some());
    assert!(validate_snippet_variable_value(&port_var, "   ").is_some());
    assert!(validate_snippet_variable_value(&port_var, "0").is_some());
    assert!(validate_snippet_variable_value(&port_var, "abc").is_some());
    assert!(validate_snippet_variable_value(&port_var, "8080").is_none());

    let enum_var = SnippetVariable {
        name: "env".to_owned(),
        label: "Environment".to_owned(),
        description: String::new(),
        kind: SnippetVariableKind::Enum,
        required: true,
        default_value: None,
        suggestions: vec!["dev".to_owned(), "prod".to_owned()],
        validation: None,
        render_strategy: SnippetVariableRenderStrategy::ShellArg,
        sensitive: false,
    };
    assert!(validate_snippet_variable_value(&enum_var, "staging").is_some());
    assert!(validate_snippet_variable_value(&enum_var, "prod").is_none());

    let regex_var = SnippetVariable {
        name: "tag".to_owned(),
        label: "Tag".to_owned(),
        description: String::new(),
        kind: SnippetVariableKind::Text,
        required: false,
        default_value: None,
        suggestions: Vec::new(),
        validation: Some("^v[0-9]+\\.[0-9]+$".to_owned()),
        render_strategy: SnippetVariableRenderStrategy::ShellArg,
        sensitive: false,
    };
    assert!(validate_snippet_variable_value(&regex_var, "").is_none());
    assert!(validate_snippet_variable_value(&regex_var, "latest").is_some());
    assert!(validate_snippet_variable_value(&regex_var, "v1.2").is_none());
}

#[test]
fn snippet_preview_renders_values_masks_secrets_and_keeps_missing_placeholders() {
    let definition = SnippetDefinition {
        id: "preview-test".to_owned(),
        title: "Login".to_owned(),
        command: "curl -H 'Authorization: {{token}}' https://{{host}}:{{port}}".to_owned(),
        description: None,
        tags: Vec::new(),
        sort_order: 0,
        scope: SnippetScope::Any,
        category: None,
        risk: SnippetRisk::Inspect,
        default_action: SnippetDefaultAction::Insert,
        variables: vec![
            SnippetVariable {
                name: "token".to_owned(),
                label: "Token".to_owned(),
                description: String::new(),
                kind: SnippetVariableKind::Secret,
                required: true,
                default_value: None,
                suggestions: Vec::new(),
                validation: None,
                render_strategy: SnippetVariableRenderStrategy::ShellArg,
                sensitive: true,
            },
            SnippetVariable {
                name: "host".to_owned(),
                label: "Host".to_owned(),
                description: String::new(),
                kind: SnippetVariableKind::Host,
                required: true,
                default_value: None,
                suggestions: Vec::new(),
                validation: None,
                render_strategy: SnippetVariableRenderStrategy::ShellArg,
                sensitive: false,
            },
            SnippetVariable {
                name: "port".to_owned(),
                label: "Port".to_owned(),
                description: String::new(),
                kind: SnippetVariableKind::Port,
                required: false,
                default_value: None,
                suggestions: Vec::new(),
                validation: None,
                render_strategy: SnippetVariableRenderStrategy::ValidatedRaw,
                sensitive: false,
            },
        ],
        context_bindings: Vec::new(),
        derived_from: None,
    };
    let values = BTreeMap::from([
        ("token".to_owned(), "super-secret-value".to_owned()),
        ("host".to_owned(), "api.example.com".to_owned()),
        ("port".to_owned(), String::new()),
    ]);
    let preview = render_snippet_preview_command(&definition, &values);
    assert_eq!(
        preview,
        "curl -H 'Authorization: ••••••' https://api.example.com:{{port}}"
    );
    assert!(!preview.contains("super-secret-value"));
}

#[test]
fn snippet_usage_follow_up_uses_application_runtime_and_ignores_failure() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("snippet follow-up runtime should start");
    runtime.block_on(tokio::task::yield_now());
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let evidence = Arc::new(Mutex::new(SnippetUsageRuntimeEvidence::default()));
    assert!(tokio::runtime::Handle::try_current().is_err());

    let builder_evidence = evidence.clone();
    block_on(record_snippet_usage_best_effort(executor, move || {
        let builder_has_tokio_runtime = tokio::runtime::Handle::try_current().is_ok();
        builder_evidence
            .lock()
            .expect("test evidence lock remains available")
            .service_builder_has_tokio_runtime = builder_has_tokio_runtime;

        let service_evidence = builder_evidence;
        async move {
            let runtime_available = tokio::runtime::Handle::try_current().is_ok();
            let blocking_result = if runtime_available {
                tokio::task::spawn_blocking(|| 23_u8).await.ok()
            } else {
                None
            };
            let mut evidence = service_evidence
                .lock()
                .expect("test evidence lock remains available");
            evidence.service_has_tokio_runtime = runtime_available;
            evidence.blocking_result = blocking_result;
            Err(AppError::infrastructure(
                "simulated preference write failure",
            ))
        }
    }));

    let evidence = evidence
        .lock()
        .expect("test evidence lock remains available")
        .clone();
    assert!(evidence.service_builder_has_tokio_runtime);
    assert!(evidence.service_has_tokio_runtime);
    assert_eq!(evidence.blocking_result, Some(23));
}
