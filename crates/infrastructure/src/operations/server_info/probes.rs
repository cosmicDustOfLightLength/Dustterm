//! Builds the Linux script and reads its answer, including GPU and NPU data.

use std::collections::HashMap;

use dustterm_application::{AppError, PublicErrorCode};
use dustterm_domain::operations::{
    GpuSnapshot, NpuSnapshot, ServerInfoProbeFailure, ServerInfoProbeStatus,
};

pub(super) const SECTION_PREFIX: &str = "===DUSTTERM_SI_";
pub(super) const SECTION_SUFFIX: &str = "===";

pub(super) const SEC_OS: &str = "OS";
pub(super) const SEC_IDENTITY: &str = "IDENTITY";
pub(super) const SEC_HOSTNAME: &str = "HOSTNAME";
pub(super) const SEC_CPUINFO: &str = "CPUINFO";
pub(super) const SEC_UPTIME: &str = "UPTIME";
pub(super) const SEC_UPTIME_BEFORE: &str = "UPTIME_BEFORE";
pub(super) const SEC_UPTIME_AFTER: &str = "UPTIME_AFTER";
pub(super) const SEC_LOADAVG: &str = "LOADAVG";
pub(super) const SEC_LOADAVG_RC: &str = "LOADAVG_RC";
pub(super) const SEC_MEMINFO: &str = "MEMINFO";
pub(super) const SEC_MEMINFO_RC: &str = "MEMINFO_RC";
pub(super) const SEC_STAT: &str = "STAT";
pub(super) const SEC_STAT_RC: &str = "STAT_RC";
pub(super) const SEC_STAT_BEFORE: &str = "STAT_BEFORE";
pub(super) const SEC_STAT_BEFORE_RC: &str = "STAT_BEFORE_RC";
pub(super) const SEC_STAT_AFTER: &str = "STAT_AFTER";
pub(super) const SEC_STAT_AFTER_RC: &str = "STAT_AFTER_RC";
pub(super) const SEC_NET_DEV: &str = "NET_DEV";
pub(super) const SEC_NET_DEV_RC: &str = "NET_DEV_RC";
pub(super) const SEC_NET_DEV_BEFORE: &str = "NET_DEV_BEFORE";
pub(super) const SEC_NET_DEV_AFTER: &str = "NET_DEV_AFTER";
pub(super) const SEC_NET_DEV_AFTER_RC: &str = "NET_DEV_AFTER_RC";
pub(super) const SEC_DISKS: &str = "DISKS";
pub(super) const SEC_DISKS_RC: &str = "DISKS_RC";
pub(super) const SEC_PROCESSES: &str = "PROCESSES";
pub(super) const SEC_PROCESSES_RC: &str = "PROCESSES_RC";
pub(super) const SEC_GPU_NVIDIA: &str = "GPU_NVIDIA";
pub(super) const SEC_GPU_NVIDIA_RC: &str = "GPU_NVIDIA_RC";
pub(super) const SEC_GPU_LSPCI: &str = "GPU_LSPCI";
pub(super) const SEC_GPU_LSPCI_RC: &str = "GPU_LSPCI_RC";
pub(super) const SEC_NPU: &str = "NPU";
pub(super) const SEC_NPU_RC: &str = "NPU_RC";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DeviceProbePlan {
    pub probe_nvidia: bool,
    pub probe_lspci: bool,
    pub probe_npu: bool,
}

impl Default for DeviceProbePlan {
    fn default() -> Self {
        Self {
            probe_nvidia: true,
            probe_lspci: true,
            probe_npu: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LinuxProbeScriptOptions {
    pub collect_static: bool,
    pub collect_fast: bool,
    pub collect_slow: bool,
    pub inline_cpu_delta: bool,
    pub device_plan: DeviceProbePlan,
}

#[derive(Debug, Default)]
pub(super) struct ParsedDeviceProbes {
    pub gpus: Vec<GpuSnapshot>,
    pub gpu_status: Option<ServerInfoProbeStatus>,
    pub npus: Vec<NpuSnapshot>,
    pub npu_status: Option<ServerInfoProbeStatus>,
    pub nvidia_not_found: Option<bool>,
    pub lspci_not_found: Option<bool>,
    pub npu_not_found: Option<bool>,
}

pub(super) fn probe_exit_status(code: i32) -> ServerInfoProbeStatus {
    let failure = match code {
        124 | 137 | 143 => ServerInfoProbeFailure::TimedOut,
        126 => ServerInfoProbeFailure::PermissionDenied,
        127 => ServerInfoProbeFailure::NotFound,
        _ => ServerInfoProbeFailure::CommandFailed,
    };
    ServerInfoProbeStatus::Unavailable(failure)
}

pub(super) fn failure_status(error: &AppError) -> ServerInfoProbeStatus {
    let failure = match error {
        AppError::RemoteExit { status: Some(126) } => ServerInfoProbeFailure::PermissionDenied,
        AppError::RemoteExit { status: Some(127) } => ServerInfoProbeFailure::NotFound,
        _ => match error.public_code() {
            PublicErrorCode::Unsupported | PublicErrorCode::CapabilityNotSupported => {
                ServerInfoProbeFailure::Unsupported
            }
            PublicErrorCode::NotFound => ServerInfoProbeFailure::NotFound,
            PublicErrorCode::Timeout => ServerInfoProbeFailure::TimedOut,
            PublicErrorCode::Invalid => ServerInfoProbeFailure::InvalidData,
            _ => ServerInfoProbeFailure::CommandFailed,
        },
    };
    ServerInfoProbeStatus::Unavailable(failure)
}

pub(super) fn build_linux_probe_script(options: LinuxProbeScriptOptions) -> String {
    let mut script = String::with_capacity(2048);
    script.push_str("_k_os=$(uname -s 2>/dev/null || true)\n");
    script.push_str("printf '===DUSTTERM_SI_OS===\\n%s\\n' \"$_k_os\"\n");
    script.push_str("case \"$_k_os\" in\n  [Ll][Ii][Nn][Uu][Xx]) ;;\n  *) exit 0 ;;\nesac\n");

    if options.collect_static {
        append_static_sections(&mut script, true);
    }

    if options.collect_fast {
        script.push_str("printf '\\n===DUSTTERM_SI_LOADAVG===\\n'\n");
        script.push_str("cat /proc/loadavg 2>/dev/null\n");
        script.push_str("_k_rc=$?\n");
        script.push_str("printf '\\n===DUSTTERM_SI_LOADAVG_RC===\\n%s\\n' \"$_k_rc\"\n");

        script.push_str("printf '\\n===DUSTTERM_SI_MEMINFO===\\n'\n");
        script.push_str("cat /proc/meminfo 2>/dev/null\n");
        script.push_str("_k_rc=$?\n");
        script.push_str("printf '\\n===DUSTTERM_SI_MEMINFO_RC===\\n%s\\n' \"$_k_rc\"\n");

        if options.inline_cpu_delta {
            script.push_str("printf '\\n===DUSTTERM_SI_UPTIME_BEFORE===\\n'\n");
            script.push_str("cat /proc/uptime 2>/dev/null || true\n");

            script.push_str("printf '\\n===DUSTTERM_SI_STAT_BEFORE===\\n'\n");
            script.push_str("cat /proc/stat 2>/dev/null\n");
            script.push_str("_k_rc=$?\n");
            script.push_str("printf '\\n===DUSTTERM_SI_STAT_BEFORE_RC===\\n%s\\n' \"$_k_rc\"\n");

            script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV_BEFORE===\\n'\n");
            script.push_str("cat /proc/net/dev 2>/dev/null\n");
            script.push_str("_k_rc=$?\n");
            script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV_BEFORE_RC===\\n%s\\n' \"$_k_rc\"\n");

            script.push_str("sleep 0.2 2>/dev/null || sleep 1\n");

            script.push_str("printf '\\n===DUSTTERM_SI_UPTIME_AFTER===\\n'\n");
            script.push_str("cat /proc/uptime 2>/dev/null || true\n");

            script.push_str("printf '\\n===DUSTTERM_SI_STAT_AFTER===\\n'\n");
            script.push_str("cat /proc/stat 2>/dev/null\n");
            script.push_str("_k_rc=$?\n");
            script.push_str("printf '\\n===DUSTTERM_SI_STAT_AFTER_RC===\\n%s\\n' \"$_k_rc\"\n");

            script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV_AFTER===\\n'\n");
            script.push_str("cat /proc/net/dev 2>/dev/null\n");
            script.push_str("_k_rc=$?\n");
            script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV_AFTER_RC===\\n%s\\n' \"$_k_rc\"\n");
        } else {
            script.push_str("printf '\\n===DUSTTERM_SI_UPTIME===\\n'\n");
            script.push_str("cat /proc/uptime 2>/dev/null || true\n");

            script.push_str("printf '\\n===DUSTTERM_SI_STAT===\\n'\n");
            script.push_str("cat /proc/stat 2>/dev/null\n");
            script.push_str("_k_rc=$?\n");
            script.push_str("printf '\\n===DUSTTERM_SI_STAT_RC===\\n%s\\n' \"$_k_rc\"\n");

            script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV===\\n'\n");
            script.push_str("cat /proc/net/dev 2>/dev/null\n");
            script.push_str("_k_rc=$?\n");
            script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV_RC===\\n%s\\n' \"$_k_rc\"\n");
        }
    }

    if options.collect_slow {
        append_slow_sections(&mut script, false, options.device_plan);
    }

    script.push_str("exit 0\n");
    script
}

pub(super) fn build_linux_cpu_recovery_script() -> String {
    let mut script = String::with_capacity(384);
    script.push_str("printf '===DUSTTERM_SI_STAT_BEFORE===\\n'\n");
    script.push_str("cat /proc/stat 2>/dev/null\n");
    script.push_str("_k_rc=$?\n");
    script.push_str("printf '\\n===DUSTTERM_SI_STAT_BEFORE_RC===\\n%s\\n' \"$_k_rc\"\n");
    script.push_str("sleep 0.2 2>/dev/null || sleep 1\n");
    script.push_str("printf '\\n===DUSTTERM_SI_STAT_AFTER===\\n'\n");
    script.push_str("cat /proc/stat 2>/dev/null\n");
    script.push_str("_k_rc=$?\n");
    script.push_str("printf '\\n===DUSTTERM_SI_STAT_AFTER_RC===\\n%s\\n' \"$_k_rc\"\n");
    script.push_str("exit 0\n");
    script
}

pub(super) fn build_container_detail_script(
    collect_static: bool,
    collect_slow: bool,
    device_plan: DeviceProbePlan,
) -> String {
    let mut script = String::with_capacity(1536);
    if collect_static {
        append_static_sections(&mut script, false);
    }
    if collect_slow {
        append_slow_sections(&mut script, true, device_plan);
    }
    script.push_str("exit 0\n");
    script
}

/// `timeout` first asks a program to end after 4 seconds and kills it a second later: one that waits
/// for a dead disk ends only when killed. The old BusyBox has no `-k`, or no `timeout` at all.
const RUN_WITH_TIME_LIMIT: &str = r#"_k_to=
if timeout -k 1 1 true >/dev/null 2>&1; then _k_to="timeout -k 1 4"; elif timeout 1 true >/dev/null 2>&1; then _k_to="timeout 4"; fi
_k_run() { $_k_to "$@"; }
"#;

/// The same units as in `ps`: percent since the process started and KiB.
const PROCESSES_FROM_PROC: &str = r#"cat /proc/uptime /proc/meminfo /proc/[0-9]*/status /proc/[0-9]*/stat 2>/dev/null | awk '
NR == 1 { up = $1 }
$1 == "MemTotal:" { total = $2 }
$1 == "Pid:" { pid = $2 }
$1 == "VmRSS:" { rss[pid] = $2 }
/^[0-9]+ \(.*\) / {
  match($0, /\(.*\) /)
  name = substr($0, RSTART + 1, RLENGTH - 3)
  split(substr($0, RSTART + RLENGTH), f, " ")
  age = up - f[20] / 100
  printf "%d %s %.1f %.1f %d %s\n", $1, f[1], (age > 0 ? (f[12] + f[13]) / age : 0), (total ? 100 * rss[$1] / total : 0), rss[$1], name
}'
"#;

fn append_static_sections(script: &mut String, include_cpuinfo: bool) {
    script.push_str("printf '\\n===DUSTTERM_SI_IDENTITY===\\n'\n");
    script.push_str("printf 'os='; uname -s 2>/dev/null || true\n");
    script.push_str("printf '\\narchitecture='; uname -m 2>/dev/null || true\n");
    script.push_str("printf '\\nkernel='; uname -r 2>/dev/null || true\n");
    script.push_str("printf '\\ndistribution='; if [ -r /etc/os-release ]; then sed -n 's/^PRETTY_NAME=//p' /etc/os-release | head -n 1; fi\n");
    script.push_str("printf '\\n'\n");

    script.push_str("printf '\\n===DUSTTERM_SI_HOSTNAME===\\n'\n");
    script.push_str("hostname 2>/dev/null || cat /proc/sys/kernel/hostname 2>/dev/null || true\n");

    if include_cpuinfo {
        script.push_str("printf '\\n===DUSTTERM_SI_CPUINFO===\\n'\n");
        script.push_str(
            "grep -m1 -E '^(model name|cpu model|Hardware|Processor)[[:space:]]*:' /proc/cpuinfo 2>/dev/null || if [ -r /proc/device-tree/model ]; then printf 'Hardware: '; tr -d '\\000' </proc/device-tree/model; fi\n",
        );
    }
}

fn append_slow_sections(script: &mut String, include_net_dev: bool, device_plan: DeviceProbePlan) {
    script.push_str(RUN_WITH_TIME_LIMIT);
    script.push_str("printf '\\n===DUSTTERM_SI_DISKS===\\n'\n");
    // A network disk that does not answer holds `df` for good, so the local ones are then read
    // without it.
    script.push_str("_k_run df -Pk 2>/dev/null\n");
    script.push_str("_k_rc=$?\n");
    script.push_str("case $_k_rc in 124 | 137) _k_run df -Pkl 2>/dev/null; _k_rc=$? ;; esac\n");
    script.push_str("printf '\\n===DUSTTERM_SI_DISKS_RC===\\n%s\\n' \"$_k_rc\"\n");

    if include_net_dev {
        script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV===\\n'\n");
        script.push_str("cat /proc/net/dev 2>/dev/null\n");
        script.push_str("_k_rc=$?\n");
        script.push_str("printf '\\n===DUSTTERM_SI_NET_DEV_RC===\\n%s\\n' \"$_k_rc\"\n");
    }

    script.push_str("printf '\\n===DUSTTERM_SI_PROCESSES===\\n'\n");
    // The `ps` of BusyBox (OpenWrt, Alpine) cannot choose columns, so the same six are then
    // counted from /proc.
    script.push_str("ps -eo pid=,stat=,%cpu=,%mem=,rss=,comm= 2>/dev/null ||\n");
    script.push_str(PROCESSES_FROM_PROC);
    script.push_str("_k_rc=$?\n");
    script.push_str("printf '\\n===DUSTTERM_SI_PROCESSES_RC===\\n%s\\n' \"$_k_rc\"\n");

    if device_plan.probe_nvidia {
        script.push_str(
            "if command -v nvidia-smi >/dev/null 2>&1; then\n  _k_nv=$(_k_run nvidia-smi --query-gpu=name,driver_version,memory.total,memory.used,utilization.gpu,temperature.gpu,power.draw --format=csv,noheader,nounits 2>/dev/null)\n  _k_nv_rc=$?\nelse\n  _k_nv=\"\"\n  _k_nv_rc=127\nfi\n",
        );
        script.push_str(
            "printf '\\n===DUSTTERM_SI_GPU_NVIDIA===\\n%s\\n===DUSTTERM_SI_GPU_NVIDIA_RC===\\n%s\\n' \"$_k_nv\" \"$_k_nv_rc\"\n",
        );
    }

    if device_plan.probe_lspci {
        if device_plan.probe_nvidia {
            script.push_str("if [ \"$_k_nv_rc\" -ne 0 ] || [ -z \"$_k_nv\" ]; then\n");
        }
        script.push_str("  printf '\\n===DUSTTERM_SI_GPU_LSPCI===\\n'\n");
        script.push_str(
            "  if command -v lspci >/dev/null 2>&1; then _k_run lspci 2>/dev/null; _k_lspci_rc=$?; else _k_lspci_rc=127; fi\n",
        );
        script.push_str("  printf '\\n===DUSTTERM_SI_GPU_LSPCI_RC===\\n%s\\n' \"$_k_lspci_rc\"\n");
        if device_plan.probe_nvidia {
            script.push_str("fi\n");
        }
    }

    if device_plan.probe_npu {
        script.push_str("printf '\\n===DUSTTERM_SI_NPU===\\n'\n");
        script.push_str(
            "if command -v npu-smi >/dev/null 2>&1; then _k_run npu-smi info 2>/dev/null; _k_npu_rc=$?; else _k_npu_rc=127; fi\n",
        );
        script.push_str("printf '\\n===DUSTTERM_SI_NPU_RC===\\n%s\\n' \"$_k_npu_rc\"\n");
    }
}

pub(super) fn parse_script_sections(output: &str) -> HashMap<&str, String> {
    let mut sections: HashMap<&str, String> = HashMap::new();
    let mut current: Option<&str> = None;
    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if let Some(name) = trimmed
            .strip_prefix(SECTION_PREFIX)
            .and_then(|rest| rest.strip_suffix(SECTION_SUFFIX))
            .filter(|name| !name.is_empty())
        {
            current = Some(name);
            sections.entry(name).or_default();
            continue;
        }
        if let Some(name) = current {
            let entry = sections.entry(name).or_default();
            if !entry.is_empty() {
                entry.push('\n');
            }
            entry.push_str(raw_line.trim_end_matches('\r'));
        }
    }
    sections
}

pub(super) fn section_exit_code(sections: &HashMap<&str, String>, key: &str) -> Option<i32> {
    sections.get(key)?.trim().parse::<i32>().ok()
}

pub(super) fn parse_script_device_probes(
    sections: &HashMap<&str, String>,
    plan: DeviceProbePlan,
) -> ParsedDeviceProbes {
    let mut parsed = ParsedDeviceProbes::default();

    let mut nvidia_status = ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::NotFound);
    let mut gpus = Vec::new();
    let mut resolved_gpu_status =
        ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::NotFound);

    if plan.probe_nvidia {
        let rc = section_exit_code(sections, SEC_GPU_NVIDIA_RC);
        match rc {
            Some(0) => {
                parsed.nvidia_not_found = Some(false);
                let raw = sections
                    .get(SEC_GPU_NVIDIA)
                    .map(String::as_str)
                    .unwrap_or("");
                match parse_nvidia_smi_csv(raw) {
                    Ok(found) if !found.is_empty() => {
                        gpus = found;
                        nvidia_status = ServerInfoProbeStatus::Available;
                        resolved_gpu_status = ServerInfoProbeStatus::Available;
                    }
                    Ok(_) => {
                        nvidia_status = ServerInfoProbeStatus::Available;
                        resolved_gpu_status = ServerInfoProbeStatus::Available;
                    }
                    Err(failure) => {
                        nvidia_status = ServerInfoProbeStatus::Unavailable(failure);
                        resolved_gpu_status = ServerInfoProbeStatus::Unavailable(failure);
                    }
                }
            }
            Some(127) => {
                parsed.nvidia_not_found = Some(true);
                nvidia_status =
                    ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::NotFound);
                resolved_gpu_status = nvidia_status.clone();
            }
            Some(code) => {
                parsed.nvidia_not_found = Some(false);
                nvidia_status = probe_exit_status(code);
                resolved_gpu_status = nvidia_status.clone();
            }
            None => {
                nvidia_status =
                    ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::InvalidData);
                resolved_gpu_status = nvidia_status.clone();
            }
        }
    }

    if gpus.is_empty()
        && !matches!(
            resolved_gpu_status,
            ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::InvalidData)
        )
    {
        if plan.probe_lspci {
            if let Some(rc) = section_exit_code(sections, SEC_GPU_LSPCI_RC) {
                match rc {
                    0 => {
                        parsed.lspci_not_found = Some(false);
                        let raw = sections
                            .get(SEC_GPU_LSPCI)
                            .map(String::as_str)
                            .unwrap_or("");
                        gpus = parse_lspci_gpus(raw);
                        resolved_gpu_status = ServerInfoProbeStatus::Available;
                    }
                    127 => {
                        parsed.lspci_not_found = Some(true);
                        let lspci_status =
                            ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::NotFound);
                        resolved_gpu_status =
                            merge_gpu_fallback_status(nvidia_status, lspci_status);
                    }
                    code => {
                        parsed.lspci_not_found = Some(false);
                        let lspci_status = probe_exit_status(code);
                        resolved_gpu_status =
                            merge_gpu_fallback_status(nvidia_status, lspci_status);
                    }
                }
            } else {
                let lspci_status =
                    ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::InvalidData);
                resolved_gpu_status = merge_gpu_fallback_status(nvidia_status, lspci_status);
            }
        } else if !plan.probe_nvidia {
            resolved_gpu_status =
                ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::NotFound);
        }
    }

    parsed.gpus = gpus;
    parsed.gpu_status = Some(resolved_gpu_status);

    if plan.probe_npu {
        let npu_status = match section_exit_code(sections, SEC_NPU_RC) {
            Some(0) => {
                parsed.npu_not_found = Some(false);
                let raw = sections.get(SEC_NPU).map(String::as_str).unwrap_or("");
                match parse_npu_smi_info(raw) {
                    Ok(npus) => {
                        parsed.npus = npus;
                        ServerInfoProbeStatus::Available
                    }
                    Err(failure) => ServerInfoProbeStatus::Unavailable(failure),
                }
            }
            Some(127) => {
                parsed.npu_not_found = Some(true);
                ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::NotFound)
            }
            Some(code) => {
                parsed.npu_not_found = Some(false);
                probe_exit_status(code)
            }
            None => ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::InvalidData),
        };
        parsed.npu_status = Some(npu_status);
    } else {
        parsed.npu_status = Some(ServerInfoProbeStatus::Unavailable(
            ServerInfoProbeFailure::NotFound,
        ));
    }

    parsed
}

fn merge_gpu_fallback_status(
    nvidia_status: ServerInfoProbeStatus,
    lspci_status: ServerInfoProbeStatus,
) -> ServerInfoProbeStatus {
    if matches!(
        nvidia_status,
        ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::PermissionDenied)
            | ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::TimedOut)
            | ServerInfoProbeStatus::Unavailable(ServerInfoProbeFailure::CommandFailed)
    ) {
        nvidia_status
    } else {
        lspci_status
    }
}

pub(super) fn parse_nvidia_smi_csv(
    output: &str,
) -> Result<Vec<GpuSnapshot>, ServerInfoProbeFailure> {
    let mut gpus = Vec::new();
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        if fields.len() < 6 || fields[0].is_empty() {
            return Err(ServerInfoProbeFailure::InvalidData);
        }
        let index = gpus.len();
        gpus.push(GpuSnapshot {
            id: index.to_string(),
            model: Some(fields[0].to_owned()),
            vendor: Some("NVIDIA".to_owned()),
            driver_version: optional_field(fields.get(1).copied()),
            memory_total_bytes: mib_field(fields.get(2).copied()),
            memory_used_bytes: mib_field(fields.get(3).copied()),
            utilization_percent: percent_field(fields.get(4).copied()),
            temperature_celsius: number_field(fields.get(5).copied()),
            power_watts: number_field(fields.get(6).copied()),
        });
    }
    Ok(gpus)
}

pub(super) fn parse_lspci_gpus(output: &str) -> Vec<GpuSnapshot> {
    output
        .lines()
        .filter_map(|line| {
            let normalized = line.to_ascii_lowercase();
            if ![
                "vga compatible controller",
                "3d controller",
                "display controller",
            ]
            .iter()
            .any(|kind| normalized.contains(kind))
            {
                return None;
            }
            let (_, model) = line.rsplit_once(": ")?;
            let model = model.trim();
            let vendor = if normalized.contains("nvidia") {
                Some("NVIDIA".to_owned())
            } else if normalized.contains("amd") || normalized.contains("ati") {
                Some("AMD".to_owned())
            } else if normalized.contains("intel") {
                Some("Intel".to_owned())
            } else {
                None
            };
            let id = line.split_whitespace().next()?.to_owned();
            (!model.is_empty()).then(|| GpuSnapshot {
                id,
                model: Some(model.to_owned()),
                vendor,
                driver_version: None,
                utilization_percent: None,
                memory_total_bytes: None,
                memory_used_bytes: None,
                temperature_celsius: None,
                power_watts: None,
            })
        })
        .collect()
}

pub(super) fn parse_npu_smi_info(output: &str) -> Result<Vec<NpuSnapshot>, ServerInfoProbeFailure> {
    let mut devices = Vec::<NpuSnapshot>::new();
    let mut active_device = None;
    for line in output.lines() {
        let columns: Vec<_> = line.split('|').map(str::trim).collect();
        if columns.len() < 4 {
            continue;
        }
        let identity = columns[1];
        let health = columns[2];
        if is_npu_health(health) {
            let mut parts = identity.split_whitespace();
            let Some(device_id) = parts.next().and_then(|part| part.parse::<u32>().ok()) else {
                continue;
            };
            let model = parts.collect::<Vec<_>>().join(" ");
            let stats: Vec<_> = numeric_values(columns[3]).into_iter().collect();
            let mut device = NpuSnapshot {
                id: device_id.to_string(),
                model: (!model.is_empty()).then_some(model),
                chip_id: None,
                health: Some(health.to_owned()),
                aicore_percent: None,
                hbm_total_bytes: None,
                hbm_used_bytes: None,
                temperature_celsius: stats.get(1).copied(),
                power_watts: stats.first().copied(),
                bus_id: None,
            };
            if device.model.is_none() {
                device.health = None;
                continue;
            }
            devices.push(device);
            active_device = Some(devices.len() - 1);
            continue;
        }

        let Some(index) = active_device else {
            continue;
        };
        let Some(chip_id) = identity.parse::<u32>().ok() else {
            continue;
        };
        if columns[2].is_empty() {
            continue;
        }
        let device = &mut devices[index];
        device.chip_id = Some(chip_id);
        device.bus_id = Some(columns[2].to_owned());
        device.id = format!("{}:{chip_id}", device.id);
        let stats: Vec<_> = columns[3].split(',').map(str::trim).collect();
        device.aicore_percent = stats.first().and_then(|value| first_number(value));
        if let Some((used, total)) = stats.get(2).and_then(|value| number_pair(value)) {
            device.hbm_used_bytes = mib_bytes(used);
            device.hbm_total_bytes = mib_bytes(total);
        }
        active_device = None;
    }
    if devices.is_empty() && !output.trim().is_empty() {
        return Err(ServerInfoProbeFailure::InvalidData);
    }
    Ok(devices)
}

fn is_npu_health(value: &str) -> bool {
    matches!(value, "OK" | "Warning" | "Alarm" | "Critical" | "UNKNOWN")
}

fn numeric_values(value: &str) -> Vec<f64> {
    value
        .split(|character: char| !(character.is_ascii_digit() || character == '.'))
        .filter_map(|part| part.parse::<f64>().ok())
        .filter(|number| number.is_finite() && *number >= 0.0)
        .collect()
}

fn number_pair(value: &str) -> Option<(f64, f64)> {
    let mut values = numeric_values(value).into_iter();
    Some((values.next()?, values.next()?))
}

fn first_number(value: &str) -> Option<f64> {
    numeric_values(value).into_iter().next()
}

fn percent_field(value: Option<&str>) -> Option<f64> {
    let value = first_number(value?)?;
    (value <= 100.0).then_some(value)
}

fn mib_field(value: Option<&str>) -> Option<u64> {
    mib_bytes(first_number(value?)?)
}

fn mib_bytes(value: f64) -> Option<u64> {
    let bytes = value * 1024.0 * 1024.0;
    (bytes.is_finite() && bytes <= u64::MAX as f64).then_some(bytes as u64)
}

fn number_field(value: Option<&str>) -> Option<f64> {
    let number = first_number(value?)?;
    (number <= 100_000.0).then_some(number)
}

fn optional_field(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty()
        && !value.eq_ignore_ascii_case("n/a")
        && !value.eq_ignore_ascii_case("not supported"))
    .then(|| value.to_owned())
}

#[cfg(test)]
mod script_file {
    use super::*;

    /// The README links to this file, so it has to show what is really sent.
    #[test]
    fn the_published_script_is_the_one_that_is_sent() {
        let sent = build_linux_probe_script(LinuxProbeScriptOptions {
            collect_static: true,
            collect_fast: true,
            collect_slow: true,
            inline_cpu_delta: true,
            device_plan: DeviceProbePlan::default(),
        });
        let published = include_str!("../../../../../docs/server-information.sh")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(sent.lines().collect::<Vec<_>>(), published);
        // Dropbear, the SSH server of OpenWrt, refuses commands longer than 9000 bytes; each
        // apostrophe grows when the script is quoted.
        assert!(sent.len() + 4 * sent.matches('\'').count() < 8_500, "too long for Dropbear");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_disk_that_does_not_answer_leaves_the_other_ones() {
        // A `df` that hangs without `-l`, as with a network disk whose server is off.
        let script = build_linux_probe_script(LinuxProbeScriptOptions {
            collect_static: false,
            collect_fast: false,
            collect_slow: true,
            inline_cpu_delta: false,
            device_plan: DeviceProbePlan {
                probe_nvidia: false,
                probe_lspci: false,
                probe_npu: false,
            },
        })
        .replace("_k_run df -Pk ", "_k_run sleep 60 ");
        let output = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .expect("sh");
        let output = String::from_utf8_lossy(&output.stdout);
        let sections = parse_script_sections(&output);
        assert_eq!(section_exit_code(&sections, SEC_DISKS_RC), Some(0));
        assert!(sections[SEC_DISKS].contains('/'));
        assert_eq!(section_exit_code(&sections, SEC_PROCESSES_RC), Some(0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn processes_can_be_read_without_ps() {
        let output = std::process::Command::new("sh")
            .args(["-c", PROCESSES_FROM_PROC])
            .output()
            .expect("sh");
        assert!(output.status.success());
        let output = String::from_utf8_lossy(&output.stdout);
        let own = std::process::id().to_string();
        let own = output
            .lines()
            .map(|line| line.split(' ').collect::<Vec<_>>())
            .find(|fields| fields[0] == own)
            .expect("this process");
        assert!(own[2].parse::<f64>().expect("processor") >= 0.);
        assert!(own[3].parse::<f64>().expect("memory") <= 100.);
        assert!(own[4].parse::<u64>().expect("KiB") > 100);
        assert!(!own[5].is_empty());
    }
}
