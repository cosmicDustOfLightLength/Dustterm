//! Short names of file targets; FileEndpoint and ContainerTarget remain the identity.

use std::collections::{HashMap, HashSet};

use dustterm_application::{
    AppError, AppResult,
    connections::management::{HostGroup, HostManagementService, HostSftpOptions},
    operations::OperationsService,
};
use dustterm_domain::{
    connections::RemoteProtocol,
    files::{ContainerRuntime, FileEndpoint},
    identity::HostId,
    operations::{ContainerListQuery, ContainerTarget},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum FileTargetNameKey {
    Host(HostId),
    Container(ContainerTarget),
}

#[derive(Clone, Default)]
pub(crate) struct FileTargetNameLookup {
    hosts: Option<HostManagementService>,
    operations: Option<std::sync::Arc<OperationsService>>,
}

impl FileTargetNameLookup {
    pub(crate) fn new(
        hosts: Option<HostManagementService>,
        operations: Option<std::sync::Arc<OperationsService>>,
    ) -> Self {
        Self { hosts, operations }
    }

    fn can_resolve(&self, key: &FileTargetNameKey) -> bool {
        match key {
            FileTargetNameKey::Host(_) => self.hosts.is_some(),
            FileTargetNameKey::Container(_) => self.operations.is_some(),
        }
    }

    pub(crate) async fn resolve(
        &self,
        key: FileTargetNameKey,
        cancellation: CancellationToken,
    ) -> AppResult<Option<String>> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Looking up the file target name was cancelled"));
        }
        let name = match key {
            FileTargetNameKey::Host(host_id) => {
                let Some(hosts) = &self.hosts else {
                    return Ok(None);
                };
                hosts
                    .load_host(&host_id)
                    .await?
                    .filter(|host| host.id == host_id)
                    .map(|host| host.name)
            }
            FileTargetNameKey::Container(target) => {
                let Some(operations) = &self.operations else {
                    return Ok(None);
                };
                operations
                    .containers
                    .list(
                        ContainerListQuery {
                            host_id: target.host_id.clone(),
                            runtime: target.runtime,
                            include_stopped: true,
                        },
                        cancellation.clone(),
                    )
                    .await?
                    .into_iter()
                    .find(|container| container.target == target)
                    .map(|container| container.name)
            }
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Looking up the file target name was cancelled"));
        }
        Ok(name.and_then(nonempty_name))
    }

    pub(crate) async fn list_sftp_hosts(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<SftpHostDirectory> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Loading the SFTP host list was cancelled"));
        }
        let Some(host_service) = &self.hosts else {
            return Err(AppError::unsupported("The host directory service is not configured"));
        };
        let hosts = host_service.list_hosts().await?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Loading the SFTP host list was cancelled"));
        }
        let mut groups = host_service.load_groups().await?.groups;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Loading the SFTP host list was cancelled"));
        }
        groups.sort_by(|left, right| {
            left.sort_order
                .cmp(&right.sort_order)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.id.cmp(&right.id))
        });
        let choices = hosts
            .into_iter()
            .filter(|host| {
                matches!(host.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
                    && HostSftpOptions::enabled_for(host.protocol, host.sftp_options.enabled)
            })
            .map(|host| SftpHostChoice {
                id: host.id,
                name: host.name,
                address: host.endpoint.host,
                username: host.endpoint.username,
                port: host.endpoint.port,
                protocol: host.protocol,
                group_id: host.group_id,
            })
            .collect();
        Ok(SftpHostDirectory {
            hosts: choices,
            groups,
        })
    }
}

pub(crate) struct SftpHostDirectory {
    pub(crate) hosts: Vec<SftpHostChoice>,
    pub(crate) groups: Vec<HostGroup>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SftpHostChoice {
    pub(crate) id: HostId,
    pub(crate) name: String,
    pub(crate) address: String,
    pub(crate) username: String,
    pub(crate) port: u16,
    pub(crate) protocol: RemoteProtocol,
    pub(crate) group_id: Option<String>,
}

impl SftpHostChoice {
    pub(crate) fn protocol_label(&self) -> String {
        match &self.protocol {
            RemoteProtocol::Ssh => "SSH".to_owned(),
            RemoteProtocol::Sftp => "SFTP".to_owned(),
            RemoteProtocol::Telnet => "Telnet".to_owned(),
            RemoteProtocol::Serial => "Serial port".to_owned(),
        }
    }
}

pub(crate) struct FileTargetNameRequest {
    pub(crate) key: FileTargetNameKey,
    pub(crate) generation: u64,
    pub(crate) cancellation: CancellationToken,
}

struct PendingFileTargetName {
    generation: u64,
    cancellation: CancellationToken,
}

#[derive(Default)]
pub(crate) struct FileTargetNameState {
    active: HashSet<FileTargetNameKey>,
    resolved: HashMap<FileTargetNameKey, Option<String>>,
    pending: HashMap<FileTargetNameKey, PendingFileTargetName>,
    next_generation: u64,
}

impl FileTargetNameState {
    pub(crate) fn synchronize(
        &mut self,
        endpoints: impl IntoIterator<Item = FileEndpoint>,
        lookup: &FileTargetNameLookup,
    ) -> Vec<FileTargetNameRequest> {
        let active = endpoints
            .into_iter()
            .flat_map(|endpoint| file_target_name_keys(&endpoint))
            .collect::<HashSet<_>>();

        self.pending.retain(|key, pending| {
            if active.contains(key) {
                true
            } else {
                pending.cancellation.cancel();
                false
            }
        });
        self.resolved.retain(|key, _| active.contains(key));
        self.active = active;

        let mut requests = Vec::new();
        for key in self.active.iter().cloned() {
            if self.resolved.contains_key(&key) || self.pending.contains_key(&key) {
                continue;
            }
            if !lookup.can_resolve(&key) {
                self.resolved.insert(key, None);
                continue;
            }

            self.next_generation = self.next_generation.wrapping_add(1).max(1);
            let generation = self.next_generation;
            let cancellation = CancellationToken::new();
            self.pending.insert(
                key.clone(),
                PendingFileTargetName {
                    generation,
                    cancellation: cancellation.clone(),
                },
            );
            requests.push(FileTargetNameRequest {
                key,
                generation,
                cancellation,
            });
        }
        requests
    }

    pub(crate) fn complete(
        &mut self,
        key: &FileTargetNameKey,
        generation: u64,
        result: AppResult<Option<String>>,
    ) -> bool {
        if !self.active.contains(key)
            || !self
                .pending
                .get(key)
                .is_some_and(|pending| pending.generation == generation)
        {
            return false;
        }
        self.pending.remove(key);
        self.resolved
            .insert(key.clone(), result.ok().flatten().and_then(nonempty_name));
        true
    }

    pub(crate) fn invalidate_endpoint(&mut self, endpoint: &FileEndpoint) {
        for key in file_target_name_keys(endpoint) {
            self.resolved.remove(&key);
            if let Some(pending) = self.pending.remove(&key) {
                pending.cancellation.cancel();
            }
        }
    }

    fn name(&self, key: &FileTargetNameKey) -> Option<&str> {
        self.resolved.get(key).and_then(Option::as_deref)
    }

    pub(crate) fn display(&self, endpoint: &FileEndpoint) -> FileTargetDisplay {
        match endpoint {
            FileEndpoint::Local { .. } => FileTargetDisplay {
                compact: crate::locale::text("This device").to_string(),
                detail: crate::locale::text("This device").to_string(),
            },
            FileEndpoint::Remote { host_id, .. } => {
                let name = self.name(&FileTargetNameKey::Host(host_id.clone()));
                let short = name
                    .map(str::to_owned)
                    .unwrap_or_else(|| short_id(host_id.as_str()).to_owned());
                let detail = name.map_or_else(
                    || format!("{} {}", crate::locale::text("SSH host"), host_id),
                    |name| format!("SSH · {name} · {host_id}"),
                );
                FileTargetDisplay {
                    compact: format!("SSH · {short}"),
                    detail,
                }
            }
            FileEndpoint::Container {
                host_id,
                runtime,
                container_id,
                ..
            } => {
                let target = ContainerTarget {
                    host_id: host_id.clone(),
                    runtime: *runtime,
                    container_id: container_id.clone(),
                };
                let host_name = host_id
                    .as_ref()
                    .and_then(|host| self.name(&FileTargetNameKey::Host(host.clone())));
                let container_name = self.name(&FileTargetNameKey::Container(target));
                let runtime_label = container_runtime_label(*runtime);
                let container_compact = container_name
                    .map(str::to_owned)
                    .unwrap_or_else(|| short_id(container_id).to_owned());
                let container_detail = container_name.map_or_else(
                    || format!("{} {container_id}", crate::locale::text("container")),
                    |name| format!("{name} ({container_id})"),
                );
                let host_compact = host_id.as_ref().map(|host| {
                    host_name
                        .map(str::to_owned)
                        .unwrap_or_else(|| short_id(host.as_str()).to_owned())
                });
                let host_detail = host_id.as_ref().map(|host| {
                    host_name.map_or_else(|| host.to_string(), |name| format!("{name} ({host})"))
                });
                let compact = match host_compact {
                    Some(host) => format!("{host} · {runtime_label} · {container_compact}"),
                    None => format!("{runtime_label} · {container_compact}"),
                };
                let detail = match host_detail {
                    Some(host) => format!("{host} · {runtime_label} · {container_detail}"),
                    None => format!(
                        "{} · {runtime_label} · {container_detail}",
                        crate::locale::text("This device")
                    ),
                };
                FileTargetDisplay { compact, detail }
            }
        }
    }

    pub(crate) fn endpoint_detail(&self, endpoint: &FileEndpoint) -> String {
        let target = self.display(endpoint).detail;
        match endpoint {
            FileEndpoint::Local { path } => format!("{target} · {}", path.display()),
            FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => {
                format!("{target} · {}", path.as_str())
            }
        }
    }
}

impl Drop for FileTargetNameState {
    fn drop(&mut self) {
        for pending in self.pending.values() {
            pending.cancellation.cancel();
        }
    }
}

fn file_target_name_keys(endpoint: &FileEndpoint) -> Vec<FileTargetNameKey> {
    match endpoint {
        FileEndpoint::Local { .. } => Vec::new(),
        FileEndpoint::Remote { host_id, .. } => {
            vec![FileTargetNameKey::Host(host_id.clone())]
        }
        FileEndpoint::Container {
            host_id,
            runtime,
            container_id,
            ..
        } => {
            let mut keys = Vec::with_capacity(2);
            if let Some(host_id) = host_id {
                keys.push(FileTargetNameKey::Host(host_id.clone()));
            }
            keys.push(FileTargetNameKey::Container(ContainerTarget {
                host_id: host_id.clone(),
                runtime: *runtime,
                container_id: container_id.clone(),
            }));
            keys
        }
    }
}

fn nonempty_name(name: String) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

fn short_id(value: &str) -> &str {
    value.get(..12).unwrap_or(value)
}

fn container_runtime_label(runtime: ContainerRuntime) -> String {
    match runtime {
        ContainerRuntime::Docker => crate::locale::text("Docker").to_string(),
        ContainerRuntime::Podman => crate::locale::text("Podman").to_string(),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileTargetDisplay {
    pub(crate) compact: String,
    pub(crate) detail: String,
}

#[cfg(test)]
#[path = "../../../tests/unit/files_target_names.rs"]
mod tests;
