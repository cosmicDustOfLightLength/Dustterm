
use std::collections::HashSet;

use dustterm_domain::{
    files::{ContainerRuntime, FileEndpoint, RemotePath},
    identity::HostId,
    operations::ContainerTarget,
};
use tokio_util::sync::CancellationToken;

use super::{FileTargetNameKey, FileTargetNameLookup, FileTargetNameState, PendingFileTargetName};

fn remote(host_id: &HostId, path: &str) -> FileEndpoint {
    FileEndpoint::remote(host_id.clone(), path).expect("remote path should be valid")
}

fn container(target: &ContainerTarget, path: &str) -> FileEndpoint {
    FileEndpoint::Container {
        host_id: target.host_id.clone(),
        runtime: target.runtime,
        container_id: target.container_id.clone(),
        path: RemotePath::parse_container(path).expect("container path should be valid"),
    }
}

#[test]
fn target_keys_deduplicate_paths_but_keep_complete_container_identity() {
    let host_id = HostId::new();
    let target = ContainerTarget {
        host_id: Some(host_id.clone()),
        runtime: ContainerRuntime::Docker,
        container_id: "container-one".to_owned(),
    };
    let endpoints = [
        remote(&host_id, "/srv/one"),
        remote(&host_id, "/srv/two"),
        container(&target, "/app"),
        container(&target, "/var/log"),
    ];

    let keys = endpoints
        .iter()
        .flat_map(super::file_target_name_keys)
        .collect::<HashSet<_>>();

    assert_eq!(keys.len(), 2);
    assert!(keys.contains(&FileTargetNameKey::Host(host_id.clone())));
    assert!(keys.contains(&FileTargetNameKey::Container(target.clone())));
    assert!(
        !keys.contains(&FileTargetNameKey::Container(ContainerTarget {
            host_id: Some(host_id),
            runtime: ContainerRuntime::Podman,
            container_id: target.container_id,
        }))
    );
}

#[test]
fn resolved_host_name_keeps_full_identity_in_details() {
    let host_id = HostId::parse("production-host-identifier").expect("host ID is valid");
    let endpoint = remote(&host_id, "/srv/app/config.toml");
    let key = FileTargetNameKey::Host(host_id.clone());
    let mut state = FileTargetNameState::default();
    state.active.insert(key.clone());
    state
        .resolved
        .insert(key, Some("Production SSH".to_owned()));

    let display = state.display(&endpoint);
    let detail = state.endpoint_detail(&endpoint);

    assert_eq!(display.compact, "SSH · Production SSH");
    assert!(detail.contains("Production SSH"));
    assert!(detail.contains(host_id.as_str()));
    assert!(detail.contains("/srv/app/config.toml"));
}

#[test]
fn resolved_container_display_retains_exact_target_and_path() {
    let host_id = HostId::parse("docker-host-identifier").expect("host ID is valid");
    let target = ContainerTarget {
        host_id: Some(host_id.clone()),
        runtime: ContainerRuntime::Docker,
        container_id: "container-id-123456789".to_owned(),
    };
    let endpoint = container(&target, "/app/settings.toml");
    let mut state = FileTargetNameState::default();
    state
        .active
        .insert(FileTargetNameKey::Host(host_id.clone()));
    state
        .active
        .insert(FileTargetNameKey::Container(target.clone()));
    state.resolved.insert(
        FileTargetNameKey::Host(host_id.clone()),
        Some("Build host".to_owned()),
    );
    state.resolved.insert(
        FileTargetNameKey::Container(target.clone()),
        Some("api-service".to_owned()),
    );

    let display = state.display(&endpoint);
    let detail = state.endpoint_detail(&endpoint);

    assert!(display.compact.contains("Build host"));
    assert!(display.compact.contains("Docker"));
    assert!(display.compact.contains("api-service"));
    assert!(detail.contains(host_id.as_str()));
    assert!(detail.contains(&target.container_id));
    assert!(detail.contains("/app/settings.toml"));
}

#[test]
fn missing_name_falls_back_to_short_label_and_full_id() {
    let host_id = HostId::parse("production-host-identifier").expect("host ID is valid");
    let endpoint = remote(&host_id, "/srv/app");
    let state = FileTargetNameState::default();

    let display = state.display(&endpoint);
    let detail = state.endpoint_detail(&endpoint);

    assert!(display.compact.contains(&host_id.as_str()[..12]));
    assert!(detail.contains(host_id.as_str()));
}

#[test]
fn reopened_same_target_rejects_old_generation_and_accepts_current_result() {
    let host_id = HostId::new();
    let key = FileTargetNameKey::Host(host_id.clone());
    let cancellation = CancellationToken::new();
    let mut state = FileTargetNameState::default();
    state.active.insert(key.clone());
    state.pending.insert(
        key.clone(),
        PendingFileTargetName {
            generation: 4,
            cancellation: cancellation.clone(),
        },
    );

    state.synchronize([], &FileTargetNameLookup::default());

    assert!(cancellation.is_cancelled());
    assert!(!state.complete(&key, 4, Ok(Some("late name".to_owned()))));

    state.active.insert(key.clone());
    state.pending.insert(
        key.clone(),
        PendingFileTargetName {
            generation: 5,
            cancellation: CancellationToken::new(),
        },
    );
    assert!(!state.complete(&key, 4, Ok(Some("old host name".to_owned()))));
    assert!(state.complete(&key, 5, Ok(Some("current host name".to_owned()))));
    assert!(
        !state
            .display(&remote(&host_id, "/srv/app"))
            .detail
            .contains("old host name")
    );
    assert!(
        state
            .display(&remote(&host_id, "/srv/app"))
            .detail
            .contains("current host name")
    );
}
