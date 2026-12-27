
use super::super::container_mutation::ContainerOperationOutcome;
use super::{
    compose_config_endpoint, container_operation_error, container_operation_refresh_feedback,
    forward_delete_confirmation_current, forward_save_error_is_relevant,
    kill_session_result_message, new_forward_failure_message,
    report_forward_save_error_immediately, tmux_mutation_feedback, tmux_session_creation_enabled,
};
use dustterm_application::{AppError, operations::TmuxCapability};
use dustterm_domain::{files::FileEndpoint, identity::HostId};

#[test]
fn forward_save_errors_follow_original_form_or_active_target() {
    assert!(forward_save_error_is_relevant(true, true, false));
    assert!(!forward_save_error_is_relevant(false, true, true));
    assert!(forward_save_error_is_relevant(false, false, true));
    assert!(!forward_save_error_is_relevant(false, false, false));
}

#[test]
fn forward_unknown_save_waits_for_readback_before_feedback() {
    use dustterm_application::PublicErrorCode;
    assert!(!report_forward_save_error_immediately(
        PublicErrorCode::OutcomeUnknown
    ));
    assert!(report_forward_save_error_immediately(
        PublicErrorCode::Invalid
    ));
    assert!(report_forward_save_error_immediately(
        PublicErrorCode::Conflict
    ));
}

#[test]
fn compact_tmux_feedback_keeps_unconfirmed_results_visible() {
    use dustterm_domain::operations::{TmuxMutationReceipt, TmuxSession};
    let receipt = TmuxMutationReceipt {
        session: TmuxSession {
            id: "$fixture".into(),
            name: "fixture".into(),
            attached: false,
            clients: 0,
            windows: 1,
            current_path: None,
            created_at: None,
            activity_at: None,
            target_ref: "local".into(),
        },
        refresh_required: false,
    };
    assert!(tmux_mutation_feedback(Ok(receipt.clone()), false, true).is_none());
    assert!(tmux_mutation_feedback(Ok(receipt.clone()), false, false).is_some());
    assert!(
        tmux_mutation_feedback(
            Ok(TmuxMutationReceipt {
                refresh_required: true,
                ..receipt
            }),
            false,
            true
        )
        .is_some()
    );
    let unknown = AppError::outcome_unknown("tmux result lost");
    let expected = unknown.public_message().to_owned();
    assert_eq!(
        tmux_mutation_feedback(Err(unknown), true, true).as_deref(),
        Some(expected.as_str())
    );
}

#[test]
fn forward_failure_notice_is_scoped_and_emitted_only_on_transition() {
    use dustterm_application::operations::ManagedPortForwardSnapshot;
    use dustterm_domain::operations::{ForwardKind, ForwardState, PortForward};
    let host = HostId::parse("host-a").unwrap();
    let other_host = HostId::parse("host-b").unwrap();
    let config = super::super::forms::forward_config(
        Some(host.clone()),
        "test",
        ForwardKind::Local,
        "127.0.0.1",
        "1080",
        "127.0.0.1",
        "80",
    )
    .unwrap();
    let mut row = ManagedPortForwardSnapshot {
        forward: PortForward::starting("forward-a", config),
        persistent: true,
        actual_bind: None,
        proxy_url: None,
        failure_code: None,
    };
    let previous = row.clone();
    row.forward.state = ForwardState::Failed;
    assert!(
        new_forward_failure_message(Some(&[previous]), &[row.clone()], true, Some(&host)).is_some()
    );
    assert!(new_forward_failure_message(None, &[row.clone()], true, Some(&host)).is_some());
    assert!(
        new_forward_failure_message(Some(&[row.clone()]), &[row.clone()], true, Some(&host))
            .is_none()
    );
    assert!(new_forward_failure_message(None, &[row], true, Some(&other_host)).is_none());
}

#[test]
fn missing_tmux_session_is_not_reported_as_killed() {
    let message = kill_session_result_message(Ok(false));

    assert!(message.contains("no kill was performed"));
    assert!(!message.contains("tmux session ended"));
}

#[test]
fn killed_tmux_session_uses_success_result() {
    let message = kill_session_result_message(Ok(true));

    assert!(message.contains("Ended") || message.contains("session ended"));
}

#[test]
fn tmux_kill_error_is_preserved() {
    let message = kill_session_result_message(Err(AppError::unsupported("test")));

    assert!(!message.contains("session ended"));
    assert!(!message.contains("Ended"));
}

#[test]
fn tmux_create_requires_confirmed_available_capability() {
    let available = TmuxCapability {
        target_ref: "local".to_owned(),
        available: true,
        version: Some("tmux 3.4".to_owned()),
        reason: None,
    };
    let unavailable = TmuxCapability {
        available: false,
        version: None,
        reason: Some("tmux not found".to_owned()),
        ..available.clone()
    };

    assert!(tmux_session_creation_enabled(false, true, Some(&available)));
    assert!(!tmux_session_creation_enabled(
        false,
        true,
        Some(&unavailable)
    ));
    assert!(!tmux_session_creation_enabled(false, true, None));
    assert!(!tmux_session_creation_enabled(true, true, Some(&available)));
    assert!(!tmux_session_creation_enabled(
        false,
        false,
        Some(&available)
    ));
}

#[test]
fn local_compose_config_resolves_against_absolute_working_directory() {
    let working_directory = std::env::temp_dir().join("dustterm-compose-project-test");
    assert!(working_directory.is_absolute());
    let expected_path = working_directory.join("compose.yaml");
    let working_directory = working_directory.to_string_lossy();
    let (endpoint, selection) =
        compose_config_endpoint(None, "compose.yaml", Some(working_directory.as_ref()))
            .expect("absolute local project directory resolves the config file");

    assert_eq!(selection, "compose.yaml");
    assert_eq!(
        endpoint,
        FileEndpoint::Local {
            path: expected_path,
        }
    );
}

#[test]
fn remote_compose_config_resolves_from_root_directory() {
    let host = HostId::parse("compose-root-test").expect("valid host id");
    let (endpoint, selection) =
        compose_config_endpoint(Some(host.clone()), "compose.yaml", Some("/"))
            .expect("root directory resolves a relative compose path");

    assert_eq!(selection, "compose.yaml");
    assert_eq!(
        endpoint,
        FileEndpoint::Remote {
            host_id: host,
            path: dustterm_domain::files::RemotePath::parse("/compose.yaml")
                .expect("valid remote path"),
        }
    );
}

#[test]
fn relative_compose_config_without_working_directory_is_rejected() {
    assert!(compose_config_endpoint(None, "compose.yaml", None).is_none());
    assert!(
        compose_config_endpoint(
            Some(HostId::parse("compose-relative-test").expect("valid host id")),
            "compose.yaml",
            Some("relative/project"),
        )
        .is_none()
    );
}

#[test]
fn remote_compose_windows_label_is_not_reinterpreted_as_local_file() {
    let host = HostId::new();
    assert!(
        compose_config_endpoint(
            Some(host),
            r"D:\projects\demo\compose.yaml",
            Some(r"D:\projects\demo"),
        )
        .is_none()
    );
}

#[test]
fn container_feedback_preserves_unknown_and_failed_refresh() {
    let unknown = container_operation_error(AppError::outcome_unknown("fixture unknown"), false);
    assert!(matches!(unknown, ContainerOperationOutcome::Unknown(_)));
    let (message, error) = container_operation_refresh_feedback(unknown, true);
    assert!(error);
    assert!(message.contains("fixture unknown"));
    let (_, error) =
        container_operation_refresh_feedback(ContainerOperationOutcome::Applied, false);
    assert!(error);
    let (_, error) = container_operation_refresh_feedback(ContainerOperationOutcome::Applied, true);
    assert!(!error);
}

#[test]
fn forward_delete_confirmation_rejects_stale_target_and_definition() {
    use dustterm_application::operations::{ManagedPortForwardSnapshot, PortForwardDefinition};
    use dustterm_domain::operations::{ForwardKind, PortForward};
    let config = super::super::forms::forward_config(
        Some(HostId::new()),
        "fixture",
        ForwardKind::Local,
        "127.0.0.1",
        "15432",
        "localhost",
        "5432",
    )
    .unwrap();
    let definition = PortForwardDefinition {
        id: "forward-id".to_owned(),
        config: config.clone(),
    };
    let row = ManagedPortForwardSnapshot {
        forward: PortForward::starting("forward-id", config),
        persistent: true,
        actual_bind: None,
        proxy_url: None,
        failure_code: None,
    };
    let pending = (definition.clone(), 7);
    let ready = super::super::state::SectionPhase::Ready;
    assert!(forward_delete_confirmation_current(
        &definition,
        Some(&pending),
        7,
        ready,
        Some(std::slice::from_ref(&row))
    ));
    assert!(!forward_delete_confirmation_current(
        &definition,
        Some(&pending),
        8,
        ready,
        Some(std::slice::from_ref(&row))
    ));
    assert!(!forward_delete_confirmation_current(
        &definition,
        Some(&pending),
        7,
        ready,
        Some(&[])
    ));
    let mut changed = row;
    changed.forward.config.name = "changed".to_owned();
    assert!(!forward_delete_confirmation_current(
        &definition,
        Some(&pending),
        7,
        ready,
        Some(&[changed])
    ));
}

#[test]
fn desensitized_host_label_never_exposes_raw_uuid() {
    use super::super::desensitized_host_label;

    assert_eq!(
        desensitized_host_label(Some("Prod Web"), Some("root@10.0.0.1:22")),
        "Prod Web"
    );
    assert_eq!(
        desensitized_host_label(Some("  "), Some("root@10.0.0.1:22")),
        "root@10.0.0.1:22"
    );
    let fallback = desensitized_host_label(None, None);
    assert!(fallback == "SSH host" || fallback == "SSH host");
}

#[test]
fn container_activate_reload_gate_honors_dirty_and_pending_mutation() {
    use super::super::{
        should_reload_containers_on_activate,
        state::{DirtyOperationTargets, SectionPhase},
    };
    use dustterm_domain::operations::ContainerRuntime;

    assert!(should_reload_containers_on_activate(
        SectionPhase::NotLoaded,
        false,
        false
    ));
    assert!(!should_reload_containers_on_activate(
        SectionPhase::Ready,
        false,
        false
    ));
    assert!(should_reload_containers_on_activate(
        SectionPhase::Ready,
        true,
        false
    ));
    assert!(should_reload_containers_on_activate(
        SectionPhase::Ready,
        false,
        true
    ));
    assert!(!should_reload_containers_on_activate(
        SectionPhase::Loading,
        true,
        true
    ));

    let host = Some(HostId::parse("container-dirty-host").expect("valid host id"));
    let mut dirty = DirtyOperationTargets::default();
    assert!(!dirty.container_is_dirty(&host, ContainerRuntime::Docker));
    dirty.mark_container_dirty(host.clone(), ContainerRuntime::Docker);
    assert!(dirty.container_is_dirty(&host, ContainerRuntime::Docker));
    assert!(!dirty.container_is_dirty(&host, ContainerRuntime::Podman));
    dirty.container_refreshed(&host, ContainerRuntime::Docker);
    assert!(!dirty.container_is_dirty(&host, ContainerRuntime::Docker));
}
