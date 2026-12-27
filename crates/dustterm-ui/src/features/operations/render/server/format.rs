//! Formatting, sorting and filtering of server data.

use super::super::super::ServerInfoRefreshInterval;
use super::super::super::state::{
    SectionPhase, SectionState, ServerInfoMetricSample, ServerInfoPanel, ServerNetworkFilter,
    ServerNetworkRole,
};
use super::super::localized_text;
use crate::theme::ThemeTokens;
use gpui_kit::{Hsla, IntoElement, SharedString, div, prelude::*};
use dustterm_domain::identity::HostId;
use dustterm_domain::operations::{
    ContainerRuntime, DiskSnapshot, MemorySnapshot, ProcessSnapshot, ServerInfoProbeFailure,
    ServerInfoProbeStatus, ServerInfoSnapshot, ServerInfoTarget,
};
use std::collections::HashMap;

pub(super) const SERVER_PROCESS_DEFAULT_LIMIT: usize = 8;
pub(super) const SERVER_PROCESS_EXPANDED_LIMIT: usize = 25;
pub(super) const SERVER_NETWORK_DISPLAY_LIMIT: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::features::operations) enum ServerProcessSort {
    #[default]
    Cpu,
    Memory,
}

pub(super) fn should_render_server_feedback<T>(state: &SectionState<T>) -> bool {
    state.data().is_none()
}

pub(super) fn server_refresh_disabled(
    phase: SectionPhase,
    target_available: bool,
    background_refreshing: bool,
) -> bool {
    !target_available || (phase == SectionPhase::Loading && !background_refreshing)
}

pub(super) fn server_sampling_status(
    phase: SectionPhase,
    interval: ServerInfoRefreshInterval,
    background_refreshing: bool,
    paused_after_failures: bool,
) -> SharedString {
    if background_refreshing && phase == SectionPhase::Loading {
        return if interval == ServerInfoRefreshInterval::Manual {
            crate::locale::text("Automatic sampling paused")
        } else {
            crate::locale::text("Live sampling")
        };
    }
    match phase {
        SectionPhase::Ready if interval == ServerInfoRefreshInterval::Manual => {
            crate::locale::text("Automatic sampling paused")
        }
        SectionPhase::Ready => crate::locale::text("Live sampling"),
        SectionPhase::Loading => crate::locale::text("Sampling"),
        SectionPhase::Failed if paused_after_failures => {
            crate::locale::text("Paused after failures")
        }
        SectionPhase::Failed => crate::locale::text("Sampling failed"),
        SectionPhase::Cancelled if paused_after_failures => {
            crate::locale::text("Paused after failures")
        }
        SectionPhase::Cancelled => crate::locale::text("Cancelled"),
        SectionPhase::NotLoaded => crate::locale::text("Waiting for first sample"),
    }
}

pub(super) fn server_sampling_color(
    theme: ThemeTokens,
    phase: SectionPhase,
    interval: ServerInfoRefreshInterval,
    background_refreshing: bool,
    paused_after_failures: bool,
) -> Hsla {
    if background_refreshing && phase == SectionPhase::Loading {
        return if interval == ServerInfoRefreshInterval::Manual {
            theme.monitor_paused
        } else {
            theme.monitor_live
        };
    }
    match phase {
        SectionPhase::Ready if interval == ServerInfoRefreshInterval::Manual => {
            theme.monitor_paused
        }
        SectionPhase::Ready => theme.monitor_live,
        SectionPhase::Failed if paused_after_failures => theme.monitor_paused,
        SectionPhase::Failed => theme.monitor_error,
        SectionPhase::Cancelled => theme.monitor_paused,
        SectionPhase::Loading | SectionPhase::NotLoaded => theme.muted,
    }
}

pub(super) fn server_header_status_tooltip(
    phase: SectionPhase,
    interval: ServerInfoRefreshInterval,
    target_available: bool,
    error: Option<&str>,
    sampled_at_unix_ms: Option<u64>,
    background_refreshing: bool,
    paused_after_failures: bool,
) -> SharedString {
    if !target_available {
        return crate::locale::text(
            "Current target unavailable; select an SSH host or switch to an active terminal.",
        );
    }
    let timestamp = server_timestamp_label(sampled_at_unix_ms);
    match phase {
        SectionPhase::Failed if paused_after_failures => {
            match error.map(str::trim).filter(|text| !text.is_empty()) {
                Some(reason) => crate::locale::text(format!(
                    "Sampling failed: {reason}; automatic sampling paused after repeated failures, click refresh to resume"
                )),
                None => crate::locale::text(
                    "Automatic sampling paused after repeated failures to avoid reconnect bursts. Click refresh to resume.",
                ),
            }
        }
        SectionPhase::Failed => match error.map(str::trim).filter(|text| !text.is_empty()) {
            Some(reason) => crate::locale::text(format!(
                "Sampling failed: {reason} (click refresh to retry)"
            )),
            None => crate::locale::text("Last sample failed. Click refresh to retry."),
        },
        SectionPhase::Cancelled if paused_after_failures => crate::locale::text(
            "Automatic sampling paused after repeated failures to avoid reconnect bursts. Click refresh to resume.",
        ),
        SectionPhase::Cancelled => {
            crate::locale::text("Sampling cancelled. Click refresh to retry.")
        }
        _ => {
            let status = server_sampling_status(
                phase,
                interval,
                background_refreshing,
                paused_after_failures,
            );
            if sampled_at_unix_ms.is_some() {
                crate::locale::text(format!("{status} · Updated {timestamp}"))
            } else {
                status
            }
        }
    }
}

pub(super) fn server_header_primary_title(
    target: &ServerInfoTarget,
    snapshot: Option<&ServerInfoSnapshot>,
    host_display_names: &HashMap<HostId, SharedString>,
    host_subtitles: &HashMap<HostId, SharedString>,
    target_available: bool,
) -> SharedString {
    if !target_available && snapshot.is_none() {
        return crate::locale::text("System monitor");
    }
    let effective_target = if target_available {
        target
    } else {
        snapshot.map_or(target, |item| &item.target)
    };
    let snapshot_hostname = snapshot
        .and_then(|item| item.hostname.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    match effective_target {
        ServerInfoTarget::Local => snapshot_hostname.map_or_else(
            || crate::locale::text("Local machine"),
            |name| SharedString::from(name.to_owned()),
        ),
        ServerInfoTarget::Ssh { host_id } => {
            if let Some(saved) = saved_host_display_name(host_id, host_display_names) {
                return SharedString::from(saved.to_owned());
            }
            if let Some(hostname) = snapshot_hostname {
                return SharedString::from(hostname.to_owned());
            }
            if let Some(endpoint) = host_subtitles
                .get(host_id)
                .map(SharedString::as_ref)
                .map(str::trim)
                .filter(|subtitle| !subtitle.is_empty())
                .map(server_ssh_endpoint_subtitle)
            {
                return SharedString::from(endpoint.to_owned());
            }
            SharedString::from(server_target_label(effective_target, None))
        }
        ServerInfoTarget::Container { host_id, .. } => {
            let display_name = host_id
                .as_ref()
                .and_then(|id| saved_host_display_name(id, host_display_names));
            SharedString::from(server_target_label(effective_target, display_name))
        }
    }
}

pub(super) fn server_header_target_tooltip(
    target: &ServerInfoTarget,
    snapshot: Option<&ServerInfoSnapshot>,
    host_display_names: &HashMap<HostId, SharedString>,
    host_subtitles: &HashMap<HostId, SharedString>,
    target_available: bool,
) -> SharedString {
    if !target_available && snapshot.is_none() {
        return crate::locale::text(
            "No explicit target · select an SSH host or restore the current terminal",
        );
    }
    let effective_target = if target_available {
        target
    } else {
        snapshot.map_or(target, |item| &item.target)
    };
    let host_id = server_target_host_id(effective_target);
    let display_name = host_id.and_then(|id| saved_host_display_name(id, host_display_names));
    let fallback = server_target_label(effective_target, display_name);
    let endpoint = server_target_subtitle(effective_target, host_subtitles, &fallback);
    let kind = server_page_title(effective_target);
    let mut parts = vec![format!("{kind} · {endpoint}")];
    if let Some(hostname) = snapshot
        .and_then(|item| item.hostname.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != endpoint)
    {
        parts.push(crate::locale::text(format!("Hostname: {hostname}")).to_string());
    }
    if let Some(host_id) = host_id {
        parts.push(crate::locale::text(format!("Host ID: {}", host_id.as_str())).to_string());
    }
    if !target_available {
        parts.push(localized_text("Last snapshot (target unavailable)"));
    }
    SharedString::from(parts.join(" · "))
}

pub(super) fn server_section_page(
    content: impl IntoElement,
    _theme: ThemeTokens,
    compact: bool,
    fixed: bool,
) -> impl IntoElement {
    let flattened = super::super::is_fixed_compact_operations_panel(compact, fixed);
    let mut page = div().w_full().flex().flex_col().gap_2();
    if !flattened {
        page = page
            .when(compact, |page| page.gap_1().p_2())
            .when(!compact, |page| page.p_3())
            .rounded_md();
    }
    page.child(content)
}

pub(super) fn server_system_summary(snapshot: &ServerInfoSnapshot) -> String {
    if let Some(os) = snapshot
        .operating_system
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return os.to_owned();
    }
    if let Some(arch) = snapshot
        .architecture
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return arch.to_owned();
    }
    "—".to_owned()
}

pub(super) fn server_load_pair_label(values: &[f64]) -> String {
    let valid = values
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .take(2)
        .map(|value| format!("{value:.2}"))
        .collect::<Vec<_>>();
    if valid.is_empty() {
        "—".to_owned()
    } else {
        valid.join(" / ")
    }
}

pub(super) fn network_peak_label(samples: &[ServerInfoMetricSample]) -> String {
    let peak = samples
        .iter()
        .filter_map(|sample| sample.value)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .reduce(f64::max);
    match peak {
        Some(value) => {
            crate::locale::text(format!("Peak {}", server_rate_label(Some(value)))).to_string()
        }
        None => "—".to_owned(),
    }
}

pub(super) fn server_uptime_label(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return "—".to_owned();
    };
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        crate::locale::text(format!("{days}d {hours}h")).to_string()
    } else if hours > 0 {
        crate::locale::text(format!("{hours}h {minutes}m")).to_string()
    } else if minutes > 0 {
        crate::locale::text(format!("{minutes}m")).to_string()
    } else {
        crate::locale::text(format!("{seconds}s")).to_string()
    }
}

pub(super) fn server_memory_percent(memory: &MemorySnapshot) -> Option<f64> {
    let total = memory.total_bytes.filter(|total| *total > 0)?;
    let used = memory.used_bytes.or_else(|| {
        memory
            .available_bytes
            .filter(|available| *available <= total)
            .map(|available| total - available)
    })?;
    (used <= total).then(|| used as f64 / total as f64 * 100.0)
}

pub(super) fn server_disk_percent(disk: &DiskSnapshot) -> Option<f64> {
    let total = disk.total_bytes.filter(|total| *total > 0)?;
    let used = disk.used_bytes.or_else(|| {
        disk.available_bytes
            .filter(|available| *available <= total)
            .map(|available| total - available)
    })?;
    (used <= total).then(|| used as f64 / total as f64 * 100.0)
}

pub(super) fn server_root_disk(disks: &[DiskSnapshot]) -> Option<&DiskSnapshot> {
    disks.iter().find(|disk| {
        let mount = disk.mount.as_str();
        mount == "/"
            || mount == "\\"
            || (mount.len() == 3
                && mount.as_bytes()[0].is_ascii_alphabetic()
                && mount.as_bytes()[1] == b':'
                && matches!(mount.as_bytes()[2], b'/' | b'\\'))
    })
}

pub(super) fn server_bytes_label(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "—".to_owned();
    };
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    const TIB: u64 = GIB * 1024;
    if value >= TIB {
        format!("{:.1} TB", value as f64 / TIB as f64)
    } else if value >= GIB {
        format!("{:.1} GB", value as f64 / GIB as f64)
    } else if value >= MIB {
        format!("{:.1} MB", value as f64 / MIB as f64)
    } else if value >= KIB {
        format!("{:.1} KB", value as f64 / KIB as f64)
    } else {
        format!("{value} B")
    }
}

pub(super) fn server_rate_label(value: Option<f64>) -> String {
    let Some(value) = value else {
        return localized_text("Sampling…");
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

pub(super) fn server_device_count_label(
    count: usize,
    unit_en: &str,
    status: &ServerInfoProbeStatus,
    sampled_at_unix_ms: Option<u64>,
) -> String {
    if *status != ServerInfoProbeStatus::Available || sampled_at_unix_ms.is_none() {
        return probe_sample_label(status, sampled_at_unix_ms);
    }
    crate::locale::text(format!("{count} {unit_en}")).to_string()
}

pub(super) fn network_role_label(role: ServerNetworkRole) -> String {
    match role {
        ServerNetworkRole::Bridge => localized_text("Bridge"),
        ServerNetworkRole::Loopback => localized_text("Loopback"),
        ServerNetworkRole::Physical => localized_text("Primary"),
        ServerNetworkRole::Tunnel => localized_text("Tunnel"),
        ServerNetworkRole::Virtual => localized_text("Virtual"),
    }
}

pub(super) fn compare_server_processes(
    left: &ProcessSnapshot,
    right: &ProcessSnapshot,
    sort: ServerProcessSort,
) -> std::cmp::Ordering {
    let primary = match sort {
        ServerProcessSort::Cpu => compare_optional_cpu_desc(left.cpu_percent, right.cpu_percent),
        ServerProcessSort::Memory => {
            compare_optional_memory_desc(left.memory_bytes, right.memory_bytes)
        }
    };
    let secondary = match sort {
        ServerProcessSort::Cpu => {
            compare_optional_memory_desc(left.memory_bytes, right.memory_bytes)
        }
        ServerProcessSort::Memory => compare_optional_cpu_desc(left.cpu_percent, right.cpu_percent),
    };
    primary
        .then(secondary)
        .then_with(|| left.pid.cmp(&right.pid))
}

pub(super) fn server_processes_for_display(
    processes: &[ProcessSnapshot],
    sort: ServerProcessSort,
    expanded: bool,
) -> Vec<ProcessSnapshot> {
    let limit = if expanded {
        SERVER_PROCESS_EXPANDED_LIMIT
    } else {
        SERVER_PROCESS_DEFAULT_LIMIT
    };
    let mut candidates = processes.to_vec();
    candidates.sort_by(|left, right| compare_server_processes(left, right, sort));
    candidates.truncate(limit);
    candidates
}

fn compare_optional_cpu_desc(left: Option<f64>, right: Option<f64>) -> std::cmp::Ordering {
    match (
        left.filter(|value| value.is_finite() && *value >= 0.0),
        right.filter(|value| value.is_finite() && *value >= 0.0),
    ) {
        (Some(left), Some(right)) => right.total_cmp(&left),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn compare_optional_memory_desc(left: Option<u64>, right: Option<u64>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.cmp(&left),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

pub(super) fn server_process_percent(value: Option<f64>) -> String {
    value
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map_or_else(|| "—".to_owned(), |value| format!("{value:.1}%"))
}

pub(super) fn server_gpu_utilization(
    status: &ServerInfoProbeStatus,
    sampled_at_unix_ms: Option<u64>,
    readings: impl Iterator<Item = Option<f64>>,
) -> Option<f64> {
    if *status != ServerInfoProbeStatus::Available || sampled_at_unix_ms.is_none() {
        return None;
    }
    let readings = readings
        .filter_map(|value| {
            value.filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
        })
        .collect::<Vec<_>>();
    (!readings.is_empty()).then(|| readings.iter().sum::<f64>() / readings.len() as f64)
}

pub(super) fn percentage_label(value: Option<f64>) -> String {
    value
        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
        .map_or_else(|| "—".to_owned(), |value| format!("{value:.1}%"))
}

pub(super) fn dynamic_rate_max(samples: &[ServerInfoMetricSample]) -> Option<f64> {
    samples
        .iter()
        .filter_map(|sample| sample.value)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .reduce(f64::max)
        .map(|maximum| if maximum <= 0.0 { 1.0 } else { maximum * 1.1 })
}

pub(super) fn probe_sample_label(
    status: &ServerInfoProbeStatus,
    sampled_at_unix_ms: Option<u64>,
) -> String {
    let label = match status {
        ServerInfoProbeStatus::NotSampled => {
            return localized_text("Not sampled");
        }
        ServerInfoProbeStatus::Available => localized_text("Sampled"),
        ServerInfoProbeStatus::Unavailable(reason) => match reason {
            ServerInfoProbeFailure::Unsupported => localized_text("Unsupported"),
            ServerInfoProbeFailure::NotFound => localized_text("Not found"),
            ServerInfoProbeFailure::PermissionDenied => localized_text("Permission denied"),
            ServerInfoProbeFailure::TimedOut => localized_text("Timed out"),
            ServerInfoProbeFailure::CommandFailed => localized_text("Probe command failed"),
            ServerInfoProbeFailure::InvalidData => localized_text("Invalid probe data"),
        },
    };
    match sampled_at_unix_ms {
        Some(sampled_at) => format!("{label} · {}", sample_age_label(sampled_at)),
        None => label,
    }
}

fn sample_age_label(sampled_at_unix_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default();
    let seconds = now.saturating_sub(sampled_at_unix_ms) / 1_000;
    if seconds < 2 {
        localized_text("just now")
    } else if seconds < 60 {
        crate::locale::text(format!("{seconds}s ago")).to_string()
    } else if seconds < 3_600 {
        let minutes = seconds / 60;
        crate::locale::text(format!("{minutes}m ago")).to_string()
    } else {
        let hours = seconds / 3_600;
        crate::locale::text(format!("{hours}h ago")).to_string()
    }
}

pub(super) fn server_timestamp_label(sampled_at_unix_ms: Option<u64>) -> String {
    sampled_at_unix_ms
        .and_then(|timestamp| i64::try_from(timestamp).ok())
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .map(|timestamp| {
            timestamp
                .with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "-".to_owned())
}

pub(super) fn server_panel_control_state(
    current: ServerInfoPanel,
    next: ServerInfoPanel,
    mut network_filter: ServerNetworkFilter,
    mut process_sort: ServerProcessSort,
) -> (ServerNetworkFilter, ServerProcessSort) {
    if current != next {
        match current {
            ServerInfoPanel::Overview => {}
            ServerInfoPanel::Resources => network_filter = ServerNetworkFilter::Primary,
            ServerInfoPanel::Processes => process_sort = ServerProcessSort::Cpu,
        }
    }
    (network_filter, process_sort)
}

pub(super) fn server_target_label(target: &ServerInfoTarget, host_name: Option<&str>) -> String {
    match target {
        ServerInfoTarget::Local => localized_text("Local machine"),
        ServerInfoTarget::Ssh { host_id } => host_name
            .map(str::to_owned)
            .unwrap_or_else(|| format!("SSH · {}", host_id.as_str())),
        ServerInfoTarget::Container {
            host_id,
            runtime,
            container_id,
        } => {
            let runtime = match runtime {
                ContainerRuntime::Docker => "Docker",
                ContainerRuntime::Podman => "Podman",
            };
            let host = host_id.as_ref().map_or_else(
                || localized_text("Local container"),
                |host_id| {
                    host_name
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("SSH · {}", host_id.as_str()))
                },
            );
            format!("{host} · {runtime} · {container_id}")
        }
    }
}

pub(super) fn server_target_subtitle(
    target: &ServerInfoTarget,
    host_subtitles: &HashMap<HostId, SharedString>,
    fallback: &str,
) -> String {
    match target {
        ServerInfoTarget::Local => fallback.to_owned(),
        ServerInfoTarget::Ssh { host_id } => host_subtitles
            .get(host_id)
            .map(SharedString::as_ref)
            .filter(|subtitle| !subtitle.trim().is_empty())
            .map(server_ssh_endpoint_subtitle)
            .map(str::to_owned)
            .unwrap_or_else(|| fallback.to_owned()),
        ServerInfoTarget::Container {
            host_id: Some(host_id),
            runtime,
            container_id,
        } => {
            let Some(host_subtitle) = host_subtitles
                .get(host_id)
                .map(SharedString::as_ref)
                .filter(|subtitle| !subtitle.trim().is_empty())
            else {
                return fallback.to_owned();
            };
            let runtime = match runtime {
                ContainerRuntime::Docker => "Docker",
                ContainerRuntime::Podman => "Podman",
            };
            format!("{host_subtitle} · {runtime} · {container_id}")
        }
        ServerInfoTarget::Container { host_id: None, .. } => fallback.to_owned(),
    }
}

pub(super) fn server_ssh_endpoint_subtitle(subtitle: &str) -> &str {
    subtitle.strip_suffix(" · SSH").unwrap_or(subtitle)
}

pub(super) fn server_target_host_id(target: &ServerInfoTarget) -> Option<&HostId> {
    match target {
        ServerInfoTarget::Local => None,
        ServerInfoTarget::Ssh { host_id } => Some(host_id),
        ServerInfoTarget::Container { host_id, .. } => host_id.as_ref(),
    }
}

#[allow(dead_code)]
pub(in crate::features::operations::render) fn preferred_host_display_name<'a>(
    host_id: &'a HostId,
    names: &'a HashMap<HostId, SharedString>,
) -> &'a str {
    saved_host_display_name(host_id, names).unwrap_or_else(|| host_id.as_str())
}

pub(in crate::features::operations::render) fn operations_target_label(
    host_id: &HostId,
    names: &HashMap<HostId, SharedString>,
) -> String {
    saved_host_display_name(host_id, names)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("SSH · {}", host_id.as_str()))
}

pub(super) fn saved_host_display_name<'a>(
    host_id: &HostId,
    names: &'a HashMap<HostId, SharedString>,
) -> Option<&'a str> {
    names
        .get(host_id)
        .map(SharedString::as_ref)
        .filter(|name| !name.trim().is_empty())
}

pub(super) fn server_page_title(target: &ServerInfoTarget) -> SharedString {
    match target {
        ServerInfoTarget::Local => crate::locale::text("Local server"),
        ServerInfoTarget::Ssh { .. } => crate::locale::text("Remote server"),
        ServerInfoTarget::Container { .. } => crate::locale::text("Container server"),
    }
}

pub(super) fn server_process_summary_label(
    process_count: Option<u64>,
    running_count: Option<u64>,
    language: crate::locale::UiLanguage,
) -> String {
    match (process_count, running_count) {
        (Some(total), Some(running)) => match language {
            crate::locale::UiLanguage::EnUs => format!("{total} total / {running} running"),
            crate::locale::UiLanguage::PlPl => format!("razem {total} / działa {running}"),
        },
        (Some(total), None) => match language {
            crate::locale::UiLanguage::EnUs | crate::locale::UiLanguage::PlPl => total.to_string(),
        },
        (None, _) => "-".to_owned(),
    }
}

pub(super) fn numeric_list(values: &[f64]) -> String {
    if values.is_empty() {
        "—".to_owned()
    } else {
        values
            .iter()
            .map(|value| format!("{value:.2}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

pub(super) fn memory_pair(used: Option<u64>, total: Option<u64>) -> String {
    format!(
        "{} / {}",
        server_bytes_label(used),
        server_bytes_label(total)
    )
}

pub(super) fn percent(value: Option<f64>) -> String {
    value
        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
        .map_or_else(|| "—".to_owned(), |value| format!("{value:.1}%"))
}
