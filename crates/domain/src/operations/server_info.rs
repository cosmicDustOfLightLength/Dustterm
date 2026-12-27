//! Read-only resource snapshots and network counters worth comparing.

use serde::{Deserialize, Serialize};

use crate::identity::HostId;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ServerInfoTarget {
    Local,
    Ssh {
        host_id: HostId,
    },
    Container {
        host_id: Option<HostId>,
        runtime: super::container::ContainerRuntime,
        container_id: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuSnapshot {
    pub usage_percent: Option<f64>,
    pub per_core_percent: Vec<Option<f64>>,
    pub load_average: Vec<f64>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySnapshot {
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_bytes: Option<u64>,
    pub swap_total_bytes: Option<u64>,
    pub swap_used_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskSnapshot {
    pub filesystem: String,
    pub mount: String,
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkCounterSnapshot {
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkRateSnapshot {
    pub name: String,
    pub rx_bytes_per_second: Option<f64>,
    pub tx_bytes_per_second: Option<f64>,
    pub counter_reset: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfoSampleTimes {
    pub static_info_at_unix_ms: Option<u64>,
    pub fast_at_unix_ms: Option<u64>,
    pub slow_at_unix_ms: Option<u64>,
    pub gpu_at_unix_ms: Option<u64>,
    pub npu_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "reason", rename_all = "camelCase")]
pub enum ServerInfoProbeStatus {
    #[default]
    NotSampled,
    Available,
    Unavailable(ServerInfoProbeFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServerInfoProbeFailure {
    Unsupported,
    NotFound,
    PermissionDenied,
    TimedOut,
    CommandFailed,
    InvalidData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuSnapshot {
    pub id: String,
    pub model: Option<String>,
    pub vendor: Option<String>,
    pub driver_version: Option<String>,
    pub utilization_percent: Option<f64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_used_bytes: Option<u64>,
    pub temperature_celsius: Option<f64>,
    pub power_watts: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpuSnapshot {
    pub id: String,
    pub model: Option<String>,
    pub chip_id: Option<u32>,
    pub health: Option<String>,
    pub aicore_percent: Option<f64>,
    pub hbm_total_bytes: Option<u64>,
    pub hbm_used_bytes: Option<u64>,
    pub temperature_celsius: Option<f64>,
    pub power_watts: Option<f64>,
    pub bus_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfoSnapshot {
    pub target: ServerInfoTarget,
    pub captured_at_unix_ms: u64,
    #[serde(default)]
    pub sample_times: ServerInfoSampleTimes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<u64>,
    pub hostname: Option<String>,
    pub operating_system: Option<String>,
    pub architecture: Option<String>,
    pub kernel: Option<String>,
    pub cpu: CpuSnapshot,
    pub memory: MemorySnapshot,
    pub disks: Vec<DiskSnapshot>,
    pub network_counters: Vec<NetworkCounterSnapshot>,
    pub network_rates: Vec<NetworkRateSnapshot>,
    pub process_count: Option<u64>,
    pub running_process_count: Option<u64>,
    pub processes: Vec<ProcessSnapshot>,
    #[serde(default)]
    pub disk_probe_status: ServerInfoProbeStatus,
    #[serde(default)]
    pub network_probe_status: ServerInfoProbeStatus,
    #[serde(default)]
    pub process_probe_status: ServerInfoProbeStatus,
    #[serde(default)]
    pub gpu_probe_status: ServerInfoProbeStatus,
    pub gpus: Vec<GpuSnapshot>,
    #[serde(default)]
    pub npu_probe_status: ServerInfoProbeStatus,
    pub npus: Vec<NpuSnapshot>,
}

pub fn derive_network_rate(
    previous: &NetworkCounterSnapshot,
    current: &NetworkCounterSnapshot,
    elapsed_seconds: f64,
) -> NetworkRateSnapshot {
    if previous.name != current.name || elapsed_seconds <= 0.0 || !elapsed_seconds.is_finite() {
        return NetworkRateSnapshot {
            name: current.name.clone(),
            rx_bytes_per_second: None,
            tx_bytes_per_second: None,
            counter_reset: false,
        };
    }
    let reset = current.rx_bytes < previous.rx_bytes || current.tx_bytes < previous.tx_bytes;
    NetworkRateSnapshot {
        name: current.name.clone(),
        rx_bytes_per_second: (!reset)
            .then(|| (current.rx_bytes - previous.rx_bytes) as f64 / elapsed_seconds),
        tx_bytes_per_second: (!reset)
            .then(|| (current.tx_bytes - previous.tx_bytes) as f64 / elapsed_seconds),
        counter_reset: reset,
    }
}
