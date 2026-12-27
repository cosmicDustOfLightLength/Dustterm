
use super::{
    ForwardBindScope, ForwardListViewState, ForwardScenarioCard,
    SectionPhase, bind_scope_mode, compact_endpoint_label,
    forward_copy_address, forward_direction_labels, forward_failure_reason,
    forward_host_endpoint_label, forward_host_id_detail, forward_host_label, forward_kind_badge,
    forward_kind_for_scenario, forward_list_view_state, forward_matches_host, forward_proxy_url,
    forward_route_summary, forward_route_tooltip, forward_scenario_card, forward_session_endpoints,
    forward_socks_preview_port, forward_socks_proxy_preview, forward_state_sort_rank,
    forward_topology_arrow,
};
use gpui_kit::assets::IconName;
use dustterm_application::PublicErrorCode;
use dustterm_application::operations::ManagedPortForwardSnapshot;
use dustterm_domain::identity::HostId;
use dustterm_domain::operations::{
    ForwardEndpoint, ForwardKind, ForwardState, PortForward, PortForwardConfig, ProxyApplyScope,
    ProxyProtocol,
};

#[test]
fn forward_host_label_strips_duplicate_ssh_prefix() {
    let host_id = HostId::new();

    assert_eq!(
        forward_host_label(&host_id, Some("  SSH · r41 (isolated)  ")),
        "r41 (isolated)"
    );
    assert_eq!(
        forward_host_label(&host_id, Some("Build host")),
        "Build host"
    );
}

#[test]
fn forward_host_endpoint_label_strips_only_the_ssh_suffix() {
    assert_eq!(
        forward_host_endpoint_label("alice@build.internal:2222 · SSH"),
        "alice@build.internal:2222"
    );
    assert_eq!(
        forward_host_endpoint_label("build.internal:22"),
        "build.internal:22"
    );
}

#[test]
fn forward_host_label_hides_id_but_keeps_identity_detail() {
    let host_id = HostId::new();
    let id = host_id.as_str();
    let fallback = forward_host_label(&host_id, Some(id));

    assert_ne!(fallback, id);
    assert!(fallback.to_ascii_lowercase().contains("ssh"));
    assert_eq!(forward_host_label(&host_id, Some("  ")), fallback);
    assert!(forward_host_id_detail(&host_id).contains(id));
}

#[test]
fn four_scenario_cards_map_one_to_one_with_forward_kinds() {
    let pairs = [
        (ForwardKind::Local, ForwardScenarioCard::LocalForward, "-L"),
        (
            ForwardKind::Remote,
            ForwardScenarioCard::RemoteForward,
            "-R",
        ),
        (ForwardKind::Dynamic, ForwardScenarioCard::LocalSocks, "-D"),
        (
            ForwardKind::RemoteDynamic,
            ForwardScenarioCard::RemoteSocks,
            "SOCKS",
        ),
    ];
    for (kind, card, badge) in pairs {
        assert_eq!(forward_scenario_card(kind), card);
        assert_eq!(forward_kind_for_scenario(card), kind);
        assert_eq!(forward_kind_badge(kind), badge);
    }
}

#[test]
fn left_local_right_host_topology_arrows_follow_traffic_direction() {
    assert_eq!(
        forward_topology_arrow(ForwardKind::Local, false),
        IconName::ArrowRight
    );
    assert_eq!(
        forward_topology_arrow(ForwardKind::Dynamic, false),
        IconName::ArrowRight
    );
    assert_eq!(
        forward_topology_arrow(ForwardKind::Remote, false),
        IconName::ArrowLeft
    );
    assert_eq!(
        forward_topology_arrow(ForwardKind::RemoteDynamic, false),
        IconName::ArrowLeft
    );

    assert_eq!(
        forward_topology_arrow(ForwardKind::Local, true),
        IconName::ArrowDown
    );
    assert_eq!(
        forward_topology_arrow(ForwardKind::Dynamic, true),
        IconName::ArrowDown
    );
    assert_eq!(
        forward_topology_arrow(ForwardKind::Remote, true),
        IconName::ArrowUp
    );
    assert_eq!(
        forward_topology_arrow(ForwardKind::RemoteDynamic, true),
        IconName::ArrowUp
    );
}

#[test]
fn forward_direction_labels_match_each_tunnel_kind() {
    for (kind, flow_en, openssh) in [
        (ForwardKind::Local, "Local → host", "-L"),
        (ForwardKind::Remote, "Host → local", "-R"),
        (ForwardKind::Dynamic, "Local → host network", "-D"),
        (
            ForwardKind::RemoteDynamic,
            "Host → local network",
            "remote -R SOCKS",
        ),
    ] {
        let (flow, option) = forward_direction_labels(kind);
        assert_eq!(flow.as_ref(), flow_en);
        assert_eq!(option.as_ref(), openssh);
    }
}

#[test]
fn remote_socks_preview_validates_u16_port_and_uses_placeholder_for_invalid_values() {
    assert_eq!(forward_socks_preview_port("1080"), Some(1080));
    assert_eq!(forward_socks_preview_port("0"), None);
    assert_eq!(forward_socks_preview_port("1080.5"), None);
    assert_eq!(forward_socks_preview_port("Infinity"), None);
    assert_eq!(forward_socks_preview_port("-Infinity"), None);
    assert_eq!(forward_socks_preview_port("70000"), None);
    assert_eq!(forward_socks_preview_port("not-a-port"), None);

    assert_eq!(
        forward_socks_proxy_preview("0.0.0.0", "1080"),
        "export ALL_PROXY='socks5h://127.0.0.1:1080'"
    );
    assert_eq!(
        forward_socks_proxy_preview("", "not-a-port"),
        "export ALL_PROXY='socks5h://127.0.0.1:<port>'"
    );
    assert_eq!(
        forward_socks_proxy_preview("127.0.0.1", "1080.5"),
        "export ALL_PROXY='socks5h://127.0.0.1:<port>'"
    );
    assert_eq!(
        forward_socks_proxy_preview("127.0.0.1", "Infinity"),
        "export ALL_PROXY='socks5h://127.0.0.1:<port>'"
    );
    assert_eq!(
        forward_socks_proxy_preview("127.0.0.1", "0"),
        "export ALL_PROXY='socks5h://127.0.0.1:<port>'"
    );
    assert_eq!(
        forward_socks_proxy_preview("::", "1080"),
        "export ALL_PROXY='socks5h://[::1]:1080'"
    );
    assert_eq!(
        forward_socks_proxy_preview("2001:db8::1", "1080"),
        "export ALL_PROXY='socks5h://[2001:db8::1]:1080'"
    );
    assert_eq!(
        forward_socks_proxy_preview("host'name", "22"),
        "export ALL_PROXY='socks5h://host'\\''name:22'"
    );
}

#[test]
fn bind_scope_modes_follow_main_options_and_resolve_addresses() {
    assert_eq!(bind_scope_mode("127.0.0.1"), ForwardBindScope::Loopback);
    assert_eq!(bind_scope_mode("localhost"), ForwardBindScope::Loopback);
    assert_eq!(bind_scope_mode("::1"), ForwardBindScope::Loopback);
    assert_eq!(bind_scope_mode("0.0.0.0"), ForwardBindScope::AllInterfaces);
    assert_eq!(bind_scope_mode("::"), ForwardBindScope::AllInterfaces);
    assert_eq!(bind_scope_mode("10.0.0.8"), ForwardBindScope::Custom);

    assert_eq!(
        ForwardBindScope::Loopback.resolve_host("10.0.0.8"),
        "127.0.0.1"
    );
    assert_eq!(
        ForwardBindScope::AllInterfaces.resolve_host("127.0.0.1"),
        "0.0.0.0"
    );
    assert_eq!(
        ForwardBindScope::Custom.resolve_host("10.0.0.8"),
        "10.0.0.8"
    );
    assert_eq!(ForwardBindScope::Custom.resolve_host(" "), "127.0.0.1");
}

fn managed_forward(
    kind: ForwardKind,
    bind_host: &str,
    bind_port: u16,
    destination: Option<(&str, u16)>,
    actual_bind: Option<(&str, u16)>,
) -> ManagedPortForwardSnapshot {
    let dynamic = matches!(kind, ForwardKind::Dynamic | ForwardKind::RemoteDynamic);
    let config = PortForwardConfig {
        host_id: HostId::new(),
        name: "Test tunnel".to_owned(),
        kind,
        bind: ForwardEndpoint::new(bind_host, bind_port).expect("valid bind endpoint"),
        destination: destination.map(|(host, port)| {
            ForwardEndpoint::new(host, port).expect("valid destination endpoint")
        }),
        proxy_protocol: dynamic.then_some(ProxyProtocol::Socks5),
        remote_access_scope: None,
        proxy_apply_scope: ProxyApplyScope::None,
    };
    let mut forward = PortForward::starting("forward-id", config);
    forward.state = if actual_bind.is_some() {
        ForwardState::Active
    } else {
        ForwardState::Stopped
    };
    ManagedPortForwardSnapshot {
        forward,
        persistent: true,
        actual_bind: actual_bind.map(|(host, port)| {
            ForwardEndpoint::new(host, port).expect("valid actual bind endpoint")
        }),
        proxy_url: None,
        failure_code: None,
    }
}

#[test]
fn right_rail_forward_projection_is_scoped_to_the_selected_host() {
    let forward = managed_forward(
        ForwardKind::Local,
        "127.0.0.1",
        18080,
        Some(("127.0.0.1", 80)),
        None,
    );
    assert!(forward_matches_host(
        &forward,
        Some(&forward.forward.config.host_id)
    ));
    assert!(!forward_matches_host(&forward, Some(&HostId::new())));
    assert!(!forward_matches_host(&forward, None));
}

#[test]
fn forward_endpoints_and_copy_address_unify_socks_urls() {
    let local = managed_forward(
        ForwardKind::Local,
        "127.0.0.1",
        18080,
        Some(("build.internal", 8080)),
        Some(("127.0.0.1", 18080)),
    );
    assert_eq!(
        forward_session_endpoints(&local),
        (
            "build.internal:8080".to_owned(),
            "127.0.0.1:18080".to_owned()
        )
    );
    assert_eq!(forward_copy_address(&local), "127.0.0.1:18080");
    assert_eq!(forward_proxy_url(&local), None);

    let remote = managed_forward(
        ForwardKind::Remote,
        "0.0.0.0",
        28080,
        Some(("127.0.0.1", 8080)),
        None,
    );
    assert_eq!(
        forward_session_endpoints(&remote),
        ("0.0.0.0:28080".to_owned(), "127.0.0.1:8080".to_owned())
    );
    assert_eq!(forward_copy_address(&remote), "0.0.0.0:28080");
    assert_eq!(forward_proxy_url(&remote), None);

    let dynamic = managed_forward(
        ForwardKind::Dynamic,
        "127.0.0.1",
        1080,
        None,
        Some(("127.0.0.1", 1080)),
    );
    assert_eq!(
        forward_proxy_url(&dynamic).as_deref(),
        Some("socks5h://127.0.0.1:1080")
    );
    assert_eq!(forward_copy_address(&dynamic), "socks5h://127.0.0.1:1080");

    let dynamic_all_if = managed_forward(ForwardKind::Dynamic, "0.0.0.0", 1081, None, None);
    assert_eq!(
        forward_proxy_url(&dynamic_all_if).as_deref(),
        Some("socks5h://127.0.0.1:1081")
    );
    assert_eq!(
        forward_copy_address(&dynamic_all_if),
        "socks5h://127.0.0.1:1081"
    );
}

#[test]
fn remote_socks_proxy_url_uses_runtime_value_or_safe_stopped_bind_fallback() {
    let stopped = managed_forward(ForwardKind::RemoteDynamic, "0.0.0.0", 1080, None, None);
    assert_eq!(
        forward_proxy_url(&stopped).as_deref(),
        Some("socks5h://127.0.0.1:1080")
    );
    assert_eq!(forward_copy_address(&stopped), "socks5h://127.0.0.1:1080");

    let active = managed_forward(
        ForwardKind::RemoteDynamic,
        "127.0.0.1",
        1080,
        None,
        Some(("127.0.0.1", 1080)),
    );
    let mut active_with_proxy = active;
    active_with_proxy.proxy_url = Some("socks5h://127.0.0.1:1080".to_owned());
    assert_eq!(
        forward_proxy_url(&active_with_proxy).as_deref(),
        Some("socks5h://127.0.0.1:1080")
    );
    let local_egress = forward_session_endpoints(&active_with_proxy).1;
    assert!(matches!(
        local_egress.as_str(),
        "Dustterm local network egress"
    ));
}

#[test]
fn forward_list_view_state_handles_initial_failure_and_preserves_existing_data() {
    assert_eq!(
        forward_list_view_state(false, true, SectionPhase::NotLoaded),
        ForwardListViewState::InitialLoading
    );
    assert_eq!(
        forward_list_view_state(false, true, SectionPhase::Loading),
        ForwardListViewState::InitialLoading
    );
    assert_eq!(
        forward_list_view_state(false, true, SectionPhase::Failed),
        ForwardListViewState::InitialFailed
    );
    assert_eq!(
        forward_list_view_state(false, true, SectionPhase::Cancelled),
        ForwardListViewState::InitialFailed
    );
    assert_eq!(
        forward_list_view_state(true, true, SectionPhase::Ready),
        ForwardListViewState::Empty
    );
    assert_eq!(
        forward_list_view_state(true, false, SectionPhase::Failed),
        ForwardListViewState::Populated
    );
}

#[test]
fn forward_state_sort_rank_prioritizes_active_and_failed_over_stopped() {
    assert!(
        forward_state_sort_rank(ForwardState::Active)
            < forward_state_sort_rank(ForwardState::Failed)
    );
    assert!(
        forward_state_sort_rank(ForwardState::Starting)
            < forward_state_sort_rank(ForwardState::Stopped)
    );
    assert!(
        forward_state_sort_rank(ForwardState::Closing)
            < forward_state_sort_rank(ForwardState::Stopped)
    );
    assert!(
        forward_state_sort_rank(ForwardState::Failed)
            < forward_state_sort_rank(ForwardState::Stopped)
    );
}

#[test]
fn forward_route_summary_and_failure_reason_are_human_readable_without_uuid() {
    assert_eq!(compact_endpoint_label("127.0.0.1:15432"), ":15432");
    assert_eq!(compact_endpoint_label("localhost:3000"), ":3000");
    assert_eq!(compact_endpoint_label("[::1]:1080"), ":1080");
    assert_eq!(
        compact_endpoint_label("db.internal:5432"),
        "db.internal:5432"
    );

    let mut local = managed_forward(
        ForwardKind::Local,
        "127.0.0.1",
        15432,
        Some(("127.0.0.1", 5432)),
        Some(("127.0.0.1", 15432)),
    );
    local.failure_code = Some(PublicErrorCode::Conflict);
    let host_uuid = local.forward.config.host_id.as_str().to_owned();
    let (compact, full) = forward_route_summary(&local);
    assert!(compact.contains(":15432") && compact.contains(":5432"));
    assert!(full.contains("127.0.0.1:15432") && full.contains("127.0.0.1:5432"));

    let tooltip = forward_route_tooltip(full.as_ref(), local.failure_code);
    assert!(!tooltip.contains(&host_uuid));
    assert!(tooltip.contains(forward_failure_reason(PublicErrorCode::Conflict).as_ref()));

    for code in [
        PublicErrorCode::Invalid,
        PublicErrorCode::NotFound,
        PublicErrorCode::Unsupported,
        PublicErrorCode::CapabilityNotSupported,
        PublicErrorCode::Conflict,
        PublicErrorCode::Cancelled,
        PublicErrorCode::Infrastructure,
        PublicErrorCode::OutcomeUnknown,
        PublicErrorCode::AuthenticationFailed,
        PublicErrorCode::Timeout,
        PublicErrorCode::RemoteExit,
        PublicErrorCode::ConfigurationCorrupt,
    ] {
        let reason = forward_failure_reason(code);
        assert!(!reason.is_empty());
        assert_ne!(reason.as_ref(), code.as_str());
    }
}
