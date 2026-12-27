//! Loading state of each server tool; answers to old requests are dropped.

use std::{
    collections::{HashMap, VecDeque},
    future::Future,
};

use dustterm_application::ApplicationTaskExecutor;
use dustterm_domain::{
    identity::HostId,
    operations::{
        ComposeProjectTarget, ContainerAction, ContainerRuntime, ContainerStatus, ContainerSummary,
        ContainerTarget, NetworkCounterSnapshot, NetworkRateSnapshot, ServerInfoProbeStatus,
        ServerInfoSnapshot, ServerInfoTarget, TmuxSession, TmuxTarget,
    },
};
use tokio_util::sync::CancellationToken;

use super::{OperationsSection, TmuxDetailState};

const SERVER_HISTORY_CAPACITY: usize = 60;

pub(super) fn tmux_confirmation_session_matches(
    expected: &TmuxSession,
    current: Option<&TmuxSession>,
) -> bool {
    current.is_some_and(|current| {
        expected.id == current.id
            && expected.name == current.name
            && expected.created_at == current.created_at
            && expected.target_ref == current.target_ref
    })
}

pub(super) struct TmuxKilledDetailGuard {
    target: TmuxTarget,
    target_generation: u64,
    detail_generation: u64,
    session: TmuxSession,
}

impl TmuxKilledDetailGuard {
    pub(super) fn freeze(
        target: &TmuxTarget,
        target_generation: u64,
        details: &TmuxDetailState,
        confirmed_session: Option<&TmuxSession>,
    ) -> Option<Self> {
        let session = confirmed_session?;
        if session.created_at.is_none()
            || details.session_id.as_deref() != Some(session.id.as_str())
        {
            return None;
        }
        Some(Self {
            target: target.clone(),
            target_generation,
            detail_generation: details.generation,
            session: session.clone(),
        })
    }

    pub(super) fn can_clear(
        &self,
        kill_succeeded: bool,
        target: &TmuxTarget,
        target_generation: u64,
        details: &TmuxDetailState,
        sessions: &[TmuxSession],
    ) -> bool {
        kill_succeeded
            && &self.target == target
            && self.target_generation == target_generation
            && self.detail_generation == details.generation
            && details.session_id.as_deref() == Some(self.session.id.as_str())
            && tmux_confirmation_session_matches(
                &self.session,
                sessions
                    .iter()
                    .find(|session| session.id == self.session.id),
            )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TmuxMutationIdentity {
    Create,
    Rename { session_id: String },
    Kill { session_id: String },
    Detach { session_id: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TmuxMutationFeedback {
    pub(super) target: TmuxTarget,
    pub(super) identity: TmuxMutationIdentity,
    pub(super) message: String,
}

pub(super) const TMUX_DEFERRED_FEEDBACK_CAPACITY: usize = 8;

pub(super) type TmuxFeedbackLosses = usize;

pub(super) fn defer_tmux_feedback(
    queue: &mut VecDeque<TmuxMutationFeedback>,
    losses: &mut TmuxFeedbackLosses,
    entry: TmuxMutationFeedback,
) {
    let mut dropped = 0usize;
    queue.retain(|stored| {
        if stored.target == entry.target && stored.identity == entry.identity {
            dropped += 1;
            false
        } else {
            true
        }
    });
    queue.push_back(entry);
    while queue.len() > TMUX_DEFERRED_FEEDBACK_CAPACITY {
        queue.pop_front();
        dropped += 1;
    }
    *losses = losses.saturating_add(dropped);
}

pub(super) fn tmux_feedback_loss_notice(count: TmuxFeedbackLosses) -> String {
    crate::locale::text(format!(
        "{count} earlier tmux result(s) were not shown; the bounded backlog dropped them."
    ))
    .to_string()
}

pub(super) fn take_deferred_tmux_feedback(
    queue: &mut VecDeque<TmuxMutationFeedback>,
    target: &TmuxTarget,
) -> Option<String> {
    let mut messages = Vec::new();
    queue.retain(|entry| {
        if &entry.target == target {
            messages.push(entry.message.clone());
            false
        } else {
            true
        }
    });
    (!messages.is_empty()).then(|| messages.join("\n"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ServerInfoPanel {
    #[default]
    Overview,
    Resources,
    Processes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::features::operations) enum ServerNetworkFilter {
    #[default]
    Primary,
    All,
    Virtual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(in crate::features::operations) enum ServerDiskFilter {
    #[default]
    Primary,
    All,
}

#[allow(dead_code)]
pub(super) fn is_virtual_disk_filesystem(filesystem: &str, mount: &str) -> bool {
    let fs = filesystem.trim().to_ascii_lowercase();
    let mount_lower = mount.trim().to_ascii_lowercase();
    matches!(
        fs.as_str(),
        "tmpfs" | "devtmpfs" | "overlay" | "squashfs" | "proc" | "sysfs" | "cgroup" | "cgroup2"
    ) || fs.starts_with("/dev/loop")
        || fs.starts_with("loop")
        || fs.contains("squashfs")
        || mount_lower.starts_with("/snap/")
}

pub(super) fn filtered_disks(
    disks: &[dustterm_domain::operations::DiskSnapshot],
    filter: ServerDiskFilter,
) -> Vec<&dustterm_domain::operations::DiskSnapshot> {
    match filter {
        ServerDiskFilter::All => disks.iter().collect(),
        ServerDiskFilter::Primary => {
            let primary = disks
                .iter()
                .filter(|disk| !is_virtual_disk_filesystem(&disk.filesystem, &disk.mount))
                .collect::<Vec<_>>();
            if primary.is_empty() {
                disks.iter().collect()
            } else {
                primary
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(in crate::features::operations) enum ComposeYamlOrigin {
    #[default]
    Overview,
    Containers,
    List,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerNetworkRole {
    Bridge,
    Loopback,
    Physical,
    Tunnel,
    Virtual,
}

pub(super) fn network_interface_role(name: &str) -> ServerNetworkRole {
    let name = name.to_ascii_lowercase();
    if name == "lo" {
        ServerNetworkRole::Loopback
    } else if ["br-", "bridge", "docker", "virbr"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        ServerNetworkRole::Bridge
    } else if ["tun", "tap", "tailscale", "wg", "zt"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        ServerNetworkRole::Tunnel
    } else if ["veth", "cni", "flannel", "kube-ipvs", "dummy"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        ServerNetworkRole::Virtual
    } else {
        ServerNetworkRole::Physical
    }
}

pub(super) fn filtered_network_rates<'a>(
    rates: &'a [NetworkRateSnapshot],
    counters: &[NetworkCounterSnapshot],
    filter: ServerNetworkFilter,
) -> Vec<&'a NetworkRateSnapshot> {
    let has_rate_sample = rates
        .iter()
        .any(|rate| rate.rx_bytes_per_second.is_some() || rate.tx_bytes_per_second.is_some());
    let counter_totals = counters
        .iter()
        .map(|counter| {
            (
                counter.name.as_str(),
                counter.rx_bytes as f64 + counter.tx_bytes as f64,
            )
        })
        .collect::<HashMap<_, _>>();
    let score = |rate: &NetworkRateSnapshot| {
        if has_rate_sample {
            rate.rx_bytes_per_second.unwrap_or(0.0) + rate.tx_bytes_per_second.unwrap_or(0.0)
        } else {
            counter_totals
                .get(rate.name.as_str())
                .copied()
                .unwrap_or(0.0)
        }
    };
    let mut ranked = rates.iter().collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        score(right)
            .partial_cmp(&score(left))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    match filter {
        ServerNetworkFilter::All => ranked,
        ServerNetworkFilter::Virtual => ranked
            .into_iter()
            .filter(|rate| {
                matches!(
                    network_interface_role(&rate.name),
                    ServerNetworkRole::Bridge
                        | ServerNetworkRole::Tunnel
                        | ServerNetworkRole::Virtual
                )
            })
            .collect(),
        ServerNetworkFilter::Primary => {
            let physical = ranked
                .iter()
                .copied()
                .filter(|rate| network_interface_role(&rate.name) == ServerNetworkRole::Physical)
                .collect::<Vec<_>>();
            if physical.is_empty() {
                ranked
                    .into_iter()
                    .filter(|rate| {
                        network_interface_role(&rate.name) != ServerNetworkRole::Loopback
                    })
                    .take(1)
                    .collect()
            } else {
                physical
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ContainerStatusFilter {
    #[default]
    All,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerMutationRequest {
    pub(super) target: ContainerTarget,
    pub(super) action: ContainerAction,
    pub(super) force: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ServerInfoHistorySample {
    pub(super) sampled_at_unix_ms: u64,
    pub(super) cpu_percent: Option<f64>,
    pub(super) memory_percent: Option<f64>,
    pub(super) receive_bytes_per_second: Option<f64>,
    pub(super) transmit_bytes_per_second: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ServerInfoMetricSample {
    pub(super) sampled_at_unix_ms: u64,
    pub(super) value: Option<f64>,
}

#[derive(Default)]
pub(super) struct ServerInfoHistory {
    target: Option<ServerInfoTarget>,
    samples: VecDeque<ServerInfoHistorySample>,
    disk_samples: VecDeque<ServerInfoMetricSample>,
    gpu_samples: VecDeque<ServerInfoMetricSample>,
    disk_mount: Option<String>,
    last_disk_at_unix_ms: Option<u64>,
    last_gpu_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContainerProjectGroup {
    pub(super) project: Option<String>,
    pub(super) compose_group: bool,
    pub(super) target: Option<ComposeProjectTarget>,
    pub(super) containers: Vec<ContainerSummary>,
}

impl ServerInfoHistory {
    pub(super) fn record(&mut self, snapshot: &ServerInfoSnapshot) -> bool {
        if self.target.as_ref() != Some(&snapshot.target) {
            self.target = Some(snapshot.target.clone());
            self.samples.clear();
            self.disk_samples.clear();
            self.gpu_samples.clear();
            self.disk_mount = None;
            self.last_disk_at_unix_ms = None;
            self.last_gpu_at_unix_ms = None;
        }
        let mut recorded = false;
        if let Some(sampled_at_unix_ms) = snapshot.sample_times.fast_at_unix_ms
            && self
                .samples
                .back()
                .is_none_or(|sample| sample.sampled_at_unix_ms < sampled_at_unix_ms)
        {
            let memory_percent = match (snapshot.memory.used_bytes, snapshot.memory.total_bytes) {
                (Some(used), Some(total)) if total > 0 => {
                    Some((used as f64 * 100.0 / total as f64).clamp(0.0, 100.0))
                }
                _ => None,
            };
            let (receive_bytes_per_second, transmit_bytes_per_second) =
                primary_network_rate_totals(&snapshot.network_rates, &snapshot.network_counters);
            self.samples.push_back(ServerInfoHistorySample {
                sampled_at_unix_ms,
                cpu_percent: bounded_percent(snapshot.cpu.usage_percent),
                memory_percent,
                receive_bytes_per_second,
                transmit_bytes_per_second,
            });
            trim_history(&mut self.samples);
            recorded = true;
        }

        if let Some(sampled_at_unix_ms) = snapshot.sample_times.slow_at_unix_ms
            && self
                .last_disk_at_unix_ms
                .is_none_or(|last| last < sampled_at_unix_ms)
        {
            self.last_disk_at_unix_ms = Some(sampled_at_unix_ms);
            let disk = if snapshot.disk_probe_status == ServerInfoProbeStatus::Available {
                snapshot
                    .disks
                    .iter()
                    .find(|disk| disk.mount == "/")
                    .or_else(|| snapshot.disks.first())
            } else {
                None
            };
            if let Some(disk) = disk
                && self.disk_mount.as_deref() != Some(disk.mount.as_str())
            {
                self.disk_samples.clear();
                self.disk_mount = Some(disk.mount.clone());
            }
            let value = disk.and_then(|disk| {
                let used = disk.used_bytes?;
                let total = disk.total_bytes?;
                (total > 0).then(|| bounded_percent(Some(used as f64 * 100.0 / total as f64)))?
            });
            self.disk_samples.push_back(ServerInfoMetricSample {
                sampled_at_unix_ms,
                value,
            });
            trim_history(&mut self.disk_samples);
            recorded = true;
        }

        if let Some(sampled_at_unix_ms) = snapshot.sample_times.gpu_at_unix_ms
            && self
                .last_gpu_at_unix_ms
                .is_none_or(|last| last < sampled_at_unix_ms)
        {
            self.last_gpu_at_unix_ms = Some(sampled_at_unix_ms);
            let value = if snapshot.gpu_probe_status == ServerInfoProbeStatus::Available {
                let readings = snapshot
                    .gpus
                    .iter()
                    .filter_map(|gpu| bounded_percent(gpu.utilization_percent))
                    .collect::<Vec<_>>();
                (!readings.is_empty()).then(|| readings.iter().sum::<f64>() / readings.len() as f64)
            } else {
                None
            };
            self.gpu_samples.push_back(ServerInfoMetricSample {
                sampled_at_unix_ms,
                value,
            });
            trim_history(&mut self.gpu_samples);
            recorded = true;
        }
        recorded
    }

    pub(super) fn complete_if_current(
        &mut self,
        section: &mut SectionState<ServerInfoSnapshot>,
        ticket: &LoadTicket,
        snapshot: ServerInfoSnapshot,
    ) -> bool {
        if !section.is_current(ticket) {
            return false;
        }
        self.record(&snapshot);
        section.complete(ticket, Ok(snapshot))
    }

    pub(super) fn samples(&self) -> &VecDeque<ServerInfoHistorySample> {
        &self.samples
    }

    pub(super) fn clear(&mut self) {
        self.target = None;
        self.samples.clear();
        self.disk_samples.clear();
        self.gpu_samples.clear();
        self.disk_mount = None;
        self.last_disk_at_unix_ms = None;
        self.last_gpu_at_unix_ms = None;
    }

    #[allow(dead_code)]
    pub(super) fn disk_samples(&self) -> &VecDeque<ServerInfoMetricSample> {
        &self.disk_samples
    }

    #[allow(dead_code)]
    pub(super) fn gpu_samples(&self) -> &VecDeque<ServerInfoMetricSample> {
        &self.gpu_samples
    }

    #[allow(dead_code)]
    pub(super) fn disk_mount(&self) -> Option<&str> {
        self.disk_mount.as_deref()
    }

    #[allow(dead_code)]
    pub(super) fn last_disk_at_unix_ms(&self) -> Option<u64> {
        self.last_disk_at_unix_ms
    }

    #[allow(dead_code)]
    pub(super) fn last_gpu_at_unix_ms(&self) -> Option<u64> {
        self.last_gpu_at_unix_ms
    }
}

fn bounded_percent(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
}

fn sum_network_rates(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let mut sum = 0.0;
    let mut count = 0;
    for value in values
        .flatten()
        .filter(|value| value.is_finite() && *value >= 0.0)
    {
        sum += value;
        if !sum.is_finite() {
            return None;
        }
        count += 1;
    }
    (count > 0).then_some(sum)
}

fn primary_network_rate_totals(
    rates: &[NetworkRateSnapshot],
    counters: &[NetworkCounterSnapshot],
) -> (Option<f64>, Option<f64>) {
    let primary = filtered_network_rates(rates, counters, ServerNetworkFilter::Primary);
    let receive = sum_network_rates(primary.iter().map(|rate| rate.rx_bytes_per_second));
    let transmit = sum_network_rates(primary.iter().map(|rate| rate.tx_bytes_per_second));
    (receive, transmit)
}

fn trim_history<T>(samples: &mut VecDeque<T>) {
    while samples.len() > SERVER_HISTORY_CAPACITY {
        samples.pop_front();
    }
}

pub(super) fn time_series_position(
    sampled_at_unix_ms: u64,
    value: f64,
    start_at_unix_ms: u64,
    end_at_unix_ms: u64,
    minimum: f64,
    maximum: f64,
) -> Option<(f64, f64)> {
    if !value.is_finite()
        || value < minimum
        || value > maximum
        || !minimum.is_finite()
        || !maximum.is_finite()
        || maximum <= minimum
    {
        return None;
    }
    let x = if end_at_unix_ms <= start_at_unix_ms {
        0.5
    } else {
        sampled_at_unix_ms.saturating_sub(start_at_unix_ms) as f64
            / end_at_unix_ms.saturating_sub(start_at_unix_ms) as f64
    };
    let y = 1.0 - (value - minimum) / (maximum - minimum);
    Some((x.clamp(0.0, 1.0), y))
}

pub(super) fn network_rate_label(value: Option<f64>) -> String {
    let Some(value) = value else {
        return crate::locale::text("Sampling…").to_string();
    };
    if !value.is_finite() || value < 0.0 {
        return "—".to_owned();
    }
    if value >= 1_099_511_627_776.0 {
        format!("{:.1} TB/s", value / 1_099_511_627_776.0)
    } else if value >= 1_073_741_824.0 {
        format!("{:.1} GB/s", value / 1_073_741_824.0)
    } else if value >= 1_048_576.0 {
        format!("{:.1} MB/s", value / 1_048_576.0)
    } else if value >= 1024.0 {
        format!("{:.1} KB/s", value / 1024.0)
    } else {
        format!("{value:.0} B/s")
    }
}

pub(super) fn filter_containers(
    containers: &[ContainerSummary],
    query: &str,
    status_filter: ContainerStatusFilter,
) -> Vec<ContainerSummary> {
    let query = query.trim().to_lowercase();
    containers
        .iter()
        .filter(|container| match status_filter {
            ContainerStatusFilter::All => true,
            ContainerStatusFilter::Running => container.status == ContainerStatus::Running,
        })
        .filter(|container| {
            if query.is_empty() {
                return true;
            }

            let matches = |candidate: &str| candidate.to_lowercase().contains(&query);
            let runtime = match container.target.runtime {
                ContainerRuntime::Docker => "docker",
                ContainerRuntime::Podman => "podman",
            };
            [
                container.name.as_str(),
                container.short_id.as_str(),
                container.target.container_id.as_str(),
                container.image.as_str(),
                container.status_text.as_str(),
                runtime,
            ]
            .into_iter()
            .any(matches)
                || container.ports.iter().any(|port| matches(port))
                || container.compose.as_ref().is_some_and(|compose| {
                    compose
                        .project
                        .iter()
                        .chain(compose.service.iter())
                        .chain(compose.working_dir.iter())
                        .chain(compose.config_files.iter())
                        .chain(compose.config_paths.iter())
                        .any(|candidate| matches(candidate))
                })
        })
        .cloned()
        .collect()
}

pub(super) fn compose_target(container: &ContainerSummary) -> Option<ComposeProjectTarget> {
    let metadata = container.compose.as_ref()?;
    Some(ComposeProjectTarget {
        host_id: container.target.host_id.clone(),
        runtime: container.target.runtime,
        project: metadata.project.clone()?,
        working_dir: metadata.working_dir.clone()?,
        config_files: (!metadata.config_files.is_empty()).then(|| metadata.config_files.clone())?,
    })
}

pub(super) fn group_container_projects(
    containers: Vec<ContainerSummary>,
) -> Vec<ContainerProjectGroup> {
    let mut groups: Vec<ContainerProjectGroup> = Vec::new();
    for container in containers {
        let compose_group = container.compose.is_some();
        let target = compose_target(&container);
        let project = target
            .as_ref()
            .map(|target| target.project.clone())
            .or_else(|| {
                container
                    .compose
                    .as_ref()
                    .and_then(|compose| compose.project.clone())
            });
        let existing_group = if let Some(target) = target.as_ref() {
            groups
                .iter_mut()
                .find(|group| group.target.as_ref() == Some(target))
        } else if !compose_group {
            groups.iter_mut().find(|group| !group.compose_group)
        } else {
            None
        };
        if let Some(group) = existing_group {
            group.containers.push(container);
        } else {
            groups.push(ContainerProjectGroup {
                project,
                compose_group,
                target,
                containers: vec![container],
            });
        }
    }
    groups
}

pub(super) fn group_container_projects_with_retained(
    containers: Vec<ContainerSummary>,
    projects: &[ComposeProjectTarget],
) -> Vec<ContainerProjectGroup> {
    let mut groups = group_container_projects(containers);
    for target in projects {
        if !groups
            .iter()
            .any(|group| group.target.as_ref() == Some(target))
        {
            groups.push(ContainerProjectGroup {
                project: Some(target.project.clone()),
                compose_group: true,
                target: Some(target.clone()),
                containers: Vec::new(),
            });
        }
    }
    groups
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SectionSelection {
    active: OperationsSection,
    fixed: bool,
}

impl SectionSelection {
    pub(super) const fn dashboard() -> Self {
        Self {
            active: OperationsSection::ServerInfo,
            fixed: false,
        }
    }

    pub(super) const fn fixed(section: OperationsSection) -> Self {
        Self {
            active: section,
            fixed: true,
        }
    }

    pub(super) fn select(&mut self, section: OperationsSection) -> bool {
        if self.fixed || self.active == section {
            return false;
        }
        self.active = section;
        true
    }

    pub(super) const fn active(self) -> OperationsSection {
        self.active
    }

    pub(super) const fn is_fixed(self) -> bool {
        self.fixed
    }

    pub(super) const fn refresh_scope(self) -> Option<OperationsSection> {
        if self.fixed { Some(self.active) } else { None }
    }

    pub(super) const fn watches_forwards(self) -> bool {
        !self.fixed || matches!(self.active, OperationsSection::PortForwards)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SectionPhase {
    NotLoaded,
    Loading,
    Ready,
    Failed,
    Cancelled,
}

#[derive(Clone)]
pub(super) struct LoadTicket {
    pub(super) target_generation: u64,
    pub(super) request_id: u64,
    pub(super) cancellation: CancellationToken,
}

pub(super) struct SectionState<T> {
    data: Option<T>,
    phase: SectionPhase,
    background_loading: bool,
    error: Option<String>,
    target_generation: u64,
    request_id: u64,
    cancellation: Option<CancellationToken>,
}

pub(super) struct LatestRequestState {
    request_id: u64,
    cancellation: Option<CancellationToken>,
}

#[derive(Clone)]
pub(super) struct LatestRequestTicket {
    request_id: u64,
    pub(super) cancellation: CancellationToken,
}

#[derive(Default)]
pub(super) struct DirtyOperationTargets {
    containers: Vec<(Option<HostId>, ContainerRuntime)>,
    tmux_target: Option<TmuxTarget>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TmuxMutationDisposition {
    pub(super) refresh_current_target: bool,
    pub(super) update_current_view: bool,
}

impl DirtyOperationTargets {
    pub(super) fn container_mutation_completed(
        &mut self,
        target_host: Option<HostId>,
        target_runtime: ContainerRuntime,
        current_host: &Option<HostId>,
        current_runtime: ContainerRuntime,
    ) -> bool {
        self.mark_container_dirty(target_host.clone(), target_runtime);
        target_host.as_ref() == current_host.as_ref() && target_runtime == current_runtime
    }

    pub(super) fn mark_container_dirty(
        &mut self,
        host_id: Option<HostId>,
        runtime: ContainerRuntime,
    ) {
        if !self
            .containers
            .iter()
            .any(|(host, candidate)| host == &host_id && *candidate == runtime)
        {
            self.containers.push((host_id, runtime));
        }
    }

    pub(super) fn container_refreshed(
        &mut self,
        host_id: &Option<HostId>,
        runtime: ContainerRuntime,
    ) {
        self.containers
            .retain(|(host, candidate)| host != host_id || *candidate != runtime);
    }

    pub(super) fn container_is_dirty(
        &self,
        host_id: &Option<HostId>,
        runtime: ContainerRuntime,
    ) -> bool {
        self.containers
            .iter()
            .any(|(host, candidate)| host == host_id && *candidate == runtime)
    }

    pub(super) fn tmux_mutation_completed(
        &mut self,
        target: TmuxTarget,
        current_target: &TmuxTarget,
        mutation_view_generation: u64,
        current_view_generation: u64,
    ) -> TmuxMutationDisposition {
        let refresh_current_target = &target == current_target;
        if refresh_current_target {
            self.mark_tmux_dirty(target);
        }
        TmuxMutationDisposition {
            refresh_current_target,
            update_current_view: refresh_current_target
                && mutation_view_generation == current_view_generation,
        }
    }

    pub(super) fn mark_tmux_dirty(&mut self, target: TmuxTarget) {
        self.tmux_target = Some(target);
    }

    pub(super) fn tmux_is_dirty(&self, target: &TmuxTarget) -> bool {
        self.tmux_target.as_ref() == Some(target)
    }

    pub(super) fn tmux_refreshed(&mut self, target: &TmuxTarget) {
        if self.tmux_is_dirty(target) {
            self.tmux_target = None;
        }
    }
}

impl LatestRequestState {
    pub(super) fn begin(&mut self) -> LatestRequestTicket {
        self.cancel_pending();
        self.request_id = self.request_id.wrapping_add(1).max(1);
        let cancellation = CancellationToken::new();
        self.cancellation = Some(cancellation.clone());
        LatestRequestTicket {
            request_id: self.request_id,
            cancellation,
        }
    }

    pub(super) fn is_current(&self, ticket: &LatestRequestTicket) -> bool {
        self.request_id == ticket.request_id && self.cancellation.is_some()
    }

    pub(super) fn complete(&mut self, ticket: &LatestRequestTicket) -> bool {
        if !self.is_current(ticket) {
            return false;
        }
        self.cancellation = None;
        true
    }

    pub(super) fn cancel_pending(&mut self) {
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
    }
}

impl Default for LatestRequestState {
    fn default() -> Self {
        Self {
            request_id: 0,
            cancellation: None,
        }
    }
}

impl Drop for LatestRequestState {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}

impl<T> SectionState<T> {
    pub(super) fn new() -> Self {
        Self {
            data: None,
            phase: SectionPhase::NotLoaded,
            background_loading: false,
            error: None,
            target_generation: 0,
            request_id: 0,
            cancellation: None,
        }
    }

    pub(super) fn begin(&mut self, target_generation: u64) -> LoadTicket {
        self.cancel_pending();
        self.target_generation = target_generation;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.phase = SectionPhase::Loading;
        self.background_loading = false;
        self.error = None;
        let cancellation = CancellationToken::new();
        self.cancellation = Some(cancellation.clone());
        LoadTicket {
            target_generation,
            request_id: self.request_id,
            cancellation,
        }
    }

    pub(super) fn begin_background(&mut self, target_generation: u64) -> LoadTicket {
        if self.data.is_none() {
            return self.begin(target_generation);
        }
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
        self.target_generation = target_generation;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.background_loading = true;
        let cancellation = CancellationToken::new();
        self.cancellation = Some(cancellation.clone());
        LoadTicket {
            target_generation,
            request_id: self.request_id,
            cancellation,
        }
    }

    pub(super) fn complete(&mut self, ticket: &LoadTicket, result: Result<T, String>) -> bool {
        if !self.is_current(ticket) {
            return false;
        }
        self.cancellation = None;
        self.background_loading = false;
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.phase = SectionPhase::Ready;
                self.error = None;
            }
            Err(error) => {
                self.phase = SectionPhase::Failed;
                self.error = Some(error);
            }
        }
        true
    }

    pub(super) fn cancel(&mut self, ticket: &LoadTicket) -> bool {
        if !self.is_current(ticket) {
            return false;
        }
        self.cancellation = None;
        let was_background = std::mem::replace(&mut self.background_loading, false);
        if !was_background || self.data.is_none() {
            self.phase = SectionPhase::Cancelled;
            self.error = None;
        }
        true
    }

    pub(super) fn reset(&mut self, target_generation: u64) {
        self.cancel_pending();
        self.target_generation = target_generation;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.data = None;
        self.phase = SectionPhase::NotLoaded;
        self.background_loading = false;
        self.error = None;
    }

    pub(super) fn data(&self) -> Option<&T> {
        self.data.as_ref()
    }

    pub(super) const fn phase(&self) -> SectionPhase {
        self.phase
    }

    pub(super) const fn is_loading(&self) -> bool {
        matches!(self.phase, SectionPhase::Loading) || self.background_loading
    }

    #[allow(dead_code)]
    pub(super) const fn is_background_loading(&self) -> bool {
        self.background_loading
    }

    #[cfg(test)]
    pub(super) const fn acceptance_request_id(&self) -> u64 {
        self.request_id
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn is_current(&self, ticket: &LoadTicket) -> bool {
        self.target_generation == ticket.target_generation
            && self.request_id == ticket.request_id
            && (self.phase == SectionPhase::Loading || self.background_loading)
    }

    pub(super) fn cancel_pending(&mut self) {
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
            self.request_id = self.request_id.wrapping_add(1).max(1);
            let was_background = std::mem::replace(&mut self.background_loading, false);
            if !was_background || self.data.is_none() {
                self.phase = SectionPhase::Cancelled;
                self.error = None;
            }
        }
    }
}

impl<T> Default for SectionState<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for SectionState<T> {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}

pub(super) async fn run_section_request<T, F, Fut>(
    executor: ApplicationTaskExecutor,
    request_cancellation: CancellationToken,
    operation: F,
) -> dustterm_application::AppResult<Option<T>>
where
    T: Send + 'static,
    F: FnOnce(CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = dustterm_application::AppResult<T>> + Send + 'static,
{
    executor
        .run(move |application_cancellation| {
            run_cancellable_request(application_cancellation, request_cancellation, operation)
        })
        .await
}

pub(super) async fn run_cancellable_request<T, F, Fut>(
    application_cancellation: CancellationToken,
    request_cancellation: CancellationToken,
    operation: F,
) -> dustterm_application::AppResult<Option<T>>
where
    T: Send + 'static,
    F: FnOnce(CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = dustterm_application::AppResult<T>> + Send + 'static,
{
    let operation_cancellation = application_cancellation.child_token();
    let operation = operation(operation_cancellation.clone());
    match application_cancellation
        .run_until_cancelled(request_cancellation.run_until_cancelled(operation))
        .await
    {
        Some(Some(result)) => result.map(Some),
        _ => {
            operation_cancellation.cancel();
            Ok(None)
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_state.rs"]
mod tests;
