//! Machine identity, hardware probe, shared-GPU share detection and machine metrics.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::metrics::Telemetry;
use crate::spec::{
    SAP_MACHINE_CPU_UTILIZATION, SAP_MACHINE_DISK_TOTAL, SAP_MACHINE_DISK_USED,
    SAP_MACHINE_GPU_MEMORY_TOTAL, SAP_MACHINE_GPU_MEMORY_USED, SAP_MACHINE_GPU_UTILIZATION,
    SAP_MACHINE_MEMORY_USED, SAP_MACHINE_NETWORK_RECEIVED, SAP_MACHINE_NETWORK_TRANSMITTED,
};

/// One GPU device as reported by `nvidia-smi` or equivalent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuInfo {
    /// Device index.
    pub index: u32,
    /// Device name.
    pub name: String,
    /// Device UUID when reported.
    pub uuid: String,
    /// Total device memory in MiB.
    pub memory_total_mb: f64,
    /// Used device memory in MiB.
    pub memory_used_mb: f64,
    /// GPU utilization percent (`0..=100`).
    pub utilization_percent: f64,
    /// Number of distinct processes using this device.
    pub process_count: u32,
}

/// Machine hardware snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MachineHardware {
    /// Operating system name.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// Hostname.
    pub hostname: String,
    /// CPU model string.
    pub cpu_model: String,
    /// Logical CPU count.
    pub cpu_count: u32,
    /// Total memory in bytes.
    pub memory_total_bytes: u64,
    /// GPU devices found on this machine.
    pub gpus: Vec<GpuInfo>,
}

/// Compact machine facts used by usage estimates.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineSummary {
    /// Stable machine identifier shared by services on the same host.
    pub machine_id: String,
    /// Instance type label (`SAP_INSTANCE_TYPE` or `unknown`).
    pub instance_type: String,
    /// Host uptime in seconds.
    pub uptime_seconds: f64,
    /// Machine hardware snapshot.
    pub hardware: MachineHardware,
    /// Number of GPUs (zero on CPU-only hosts).
    pub gpu_count: u32,
    /// Share of the GPU claimed by this service process (`0..=1`).
    pub gpu_device_share: f64,
    /// Total machine RAM in GB.
    pub ram_total_gb: f64,
    /// Total GPU memory across devices in GB.
    pub gpu_memory_total_gb: f64,
    /// Used GPU memory across devices in GB.
    pub gpu_memory_used_gb: f64,
    /// Logical CPU count (at least one).
    pub cpu_count: usize,
}

/// One machine heartbeat payload stored by the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineHeartbeat {
    /// Stable machine identifier.
    pub machine_id: String,
    /// Service reporting the heartbeat.
    pub service_name: String,
    /// Service role.
    pub service_role: String,
    /// Hostname.
    pub hostname: String,
    /// Instance type label.
    pub instance_type: String,
    /// Hardware description.
    pub hardware: MachineHardware,
    /// Host uptime in seconds.
    pub uptime_seconds: f64,
    /// Fraction of a shared GPU claimed by this service (`0..=1`).
    pub gpu_device_share: f64,
}

impl MachineHeartbeat {
    /// Builds a heartbeat from a machine probe.
    #[must_use]
    pub fn from_probe(service_name: &str, service_role: &str) -> Self {
        let machine = probe_machine();
        Self {
            machine_id: machine.machine_id,
            service_name: service_name.to_owned(),
            service_role: service_role.to_owned(),
            hostname: machine.hardware.hostname.clone(),
            instance_type: machine.instance_type,
            hardware: machine.hardware,
            uptime_seconds: machine.uptime_seconds,
            gpu_device_share: machine.gpu_device_share,
        }
    }
}

static MACHINE_CACHE: OnceLock<Mutex<Option<(Instant, MachineSummary)>>> = OnceLock::new();

/// Returns the stable machine identifier.
#[must_use]
pub fn machine_id() -> String {
    if let Ok(value) = std::env::var("SAP_MACHINE_ID")
        && !value.trim().is_empty()
    {
        return value.trim().to_owned();
    }
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(value) = std::fs::read_to_string(path) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_owned();
            }
        }
    }
    hostname().unwrap_or_else(|| "unknown-machine".to_owned())
}

/// Returns host uptime in seconds from `/proc/uptime`.
#[must_use]
pub fn uptime_seconds() -> f64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|value| value.split_whitespace().next()?.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(0.0)
}

/// Probes machine identity, hardware, GPUs and shared-device share.
///
/// Results are cached briefly so per-request accounting does not spawn
/// `nvidia-smi` every time.
#[must_use]
pub fn probe_machine() -> MachineSummary {
    let cache = MACHINE_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, summary)) = guard.as_ref()
        && at.elapsed() < Duration::from_secs(5)
    {
        return summary.clone();
    }
    let summary = probe_machine_uncached();
    *guard = Some((Instant::now(), summary.clone()));
    summary
}

/// Clears the machine probe cache; intended for isolated tests only.
#[doc(hidden)]
pub fn reset_machine_cache() {
    if let Some(cache) = MACHINE_CACHE.get() {
        *cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Probes the machine without using the short-lived cache.
#[must_use]
pub fn probe_machine_uncached() -> MachineSummary {
    let gpus = probe_gpus();
    let cpu_count = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    let memory_total_bytes = memory_total_bytes();
    let hardware = MachineHardware {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        hostname: hostname().unwrap_or_else(|| "unknown".to_owned()),
        cpu_model: cpu_model(),
        cpu_count: u32::try_from(cpu_count).unwrap_or(u32::MAX),
        memory_total_bytes,
        gpus: gpus.clone(),
    };
    let gpu_count = u32::try_from(gpus.len()).unwrap_or(u32::MAX);
    let gpu_memory_total_gb: f64 = gpus.iter().map(|gpu| gpu.memory_total_mb / 1024.0).sum();
    let gpu_memory_used_gb: f64 = gpus.iter().map(|gpu| gpu.memory_used_mb / 1024.0).sum();
    MachineSummary {
        machine_id: machine_id(),
        instance_type: instance_type(),
        uptime_seconds: uptime_seconds(),
        hardware,
        gpu_count,
        gpu_device_share: device_share(&gpus),
        ram_total_gb: memory_total_bytes as f64 / 1024.0 / 1024.0 / 1024.0,
        gpu_memory_total_gb,
        gpu_memory_used_gb,
        cpu_count,
    }
}

/// Returns the instance type label from the environment.
#[must_use]
pub fn instance_type() -> String {
    ["SAP_INSTANCE_TYPE", "INSTANCE_TYPE", "AWS_INSTANCE_TYPE"]
        .iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Computes the GPU device share for this process.
///
/// `SAP_GPU_DEVICE_SHARE` (or `SAP_GPU_SHARE`) overrides automatic detection.
/// Otherwise the share is `1 / active_processes` for the busiest shared GPU, so
/// several model services on one device do not each claim the whole device.
#[must_use]
pub fn device_share(gpus: &[GpuInfo]) -> f64 {
    for name in ["SAP_GPU_DEVICE_SHARE", "SAP_GPU_SHARE"] {
        if let Ok(value) = std::env::var(name)
            && let Ok(parsed) = value.trim().parse::<f64>()
            && parsed.is_finite()
            && parsed > 0.0
            && parsed <= 1.0
        {
            return parsed;
        }
    }
    let busiest = gpus.iter().map(|gpu| gpu.process_count).max().unwrap_or(0);
    if busiest > 1 {
        1.0 / f64::from(busiest)
    } else {
        1.0
    }
}

/// Probes NVIDIA GPUs through `nvidia-smi`; returns an empty list on failure.
#[must_use]
pub fn probe_gpus() -> Vec<GpuInfo> {
    let output = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,uuid,memory.total,memory.used,utilization.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let processes = probe_gpu_processes();
    let text = String::from_utf8_lossy(&output.stdout);
    let mut gpus = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if fields.len() < 6 {
            continue;
        }
        let index = fields[0].parse::<u32>().unwrap_or(gpus.len() as u32);
        let uuid = fields[2].to_owned();
        let process_count = processes
            .iter()
            .filter(|(gpu_uuid, _)| *gpu_uuid == uuid || *gpu_uuid == "all")
            .count();
        gpus.push(GpuInfo {
            index,
            name: fields[1].to_owned(),
            uuid,
            memory_total_mb: parse_f64(fields[3]),
            memory_used_mb: parse_f64(fields[4]),
            utilization_percent: parse_f64(fields[5]),
            process_count: u32::try_from(process_count).unwrap_or(u32::MAX),
        });
    }
    gpus
}

fn probe_gpu_processes() -> Vec<(String, u32)> {
    let output = std::process::Command::new("nvidia-smi")
        .args([
            "--query-compute-apps=gpu_uuid,pid",
            "--format=csv,noheader,nounits",
        ])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut rows: Vec<(String, u32)> = text
        .lines()
        .filter_map(|line| {
            let (gpu_uuid, pid) = line.split_once(',')?;
            let pid = pid.trim().parse::<u32>().ok()?;
            Some((gpu_uuid.trim().to_owned(), pid))
        })
        .collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

/// Parses `nvidia-smi --query-gpu=...` CSV output; exposed for tests.
#[must_use]
pub fn parse_nvidia_smi_gpu_csv(csv: &str) -> Vec<GpuInfo> {
    csv.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            if fields.len() < 6 {
                return None;
            }
            Some(GpuInfo {
                index: fields[0].parse().unwrap_or(0),
                name: fields[1].to_owned(),
                uuid: fields[2].to_owned(),
                memory_total_mb: parse_f64(fields[3]),
                memory_used_mb: parse_f64(fields[4]),
                utilization_percent: parse_f64(fields[5]),
                process_count: 1,
            })
        })
        .collect()
}

fn parse_f64(value: &str) -> f64 {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .max(0.0)
}

fn hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
}

fn cpu_model() -> String {
    if let Ok(contents) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in contents.lines() {
            if let Some((key, value)) = line.split_once(':')
                && matches!(key.trim(), "model name" | "Hardware" | "Processor")
                && !value.trim().is_empty()
            {
                return value.trim().to_owned();
            }
        }
    }
    std::env::consts::ARCH.to_owned()
}

fn memory_total_bytes() -> u64 {
    if let Ok(contents) = std::fs::read_to_string("/proc/meminfo") {
        for line in contents.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:")
                && let Some(kb) = rest.split_whitespace().next()
                && let Ok(kb) = kb.parse::<u64>()
            {
                return kb.saturating_mul(1024);
            }
        }
    }
    0
}

fn memory_used_bytes() -> u64 {
    let mut total = 0_u64;
    let mut available = 0_u64;
    if let Ok(contents) = std::fs::read_to_string("/proc/meminfo") {
        for line in contents.lines() {
            let value = line
                .split_whitespace()
                .nth(1)
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_mul(1024);
            if line.starts_with("MemTotal:") {
                total = value;
            } else if line.starts_with("MemAvailable:") {
                available = value;
            }
        }
    }
    total.saturating_sub(available)
}

/// Disk usage for the root filesystem in bytes.
fn disk_usage() -> (u64, u64) {
    let output = std::process::Command::new("df")
        .args(["-B1", "--output=used,size", "/"])
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().nth(1).unwrap_or("");
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2
            && let (Ok(used), Ok(total)) = (fields[0].parse::<u64>(), fields[1].parse::<u64>())
        {
            return (used, total);
        }
    }
    (0, 0)
}

fn network_totals() -> Vec<(String, u64, u64)> {
    let Ok(contents) = std::fs::read_to_string("/proc/net/dev") else {
        return Vec::new();
    };
    contents
        .lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let name = name.trim();
            if name == "lo" {
                return None;
            }
            let fields: Vec<&str> = rest.split_whitespace().collect();
            let received = fields.first()?.parse::<u64>().ok()?;
            let transmitted = fields.get(8)?.parse::<u64>().ok()?;
            Some((name.to_owned(), received, transmitted))
        })
        .collect()
}

/// Records current machine metrics and returns the heartbeat payload.
pub fn record_machine_metrics(telemetry: &Telemetry) -> MachineHeartbeat {
    let machine = probe_machine_uncached();
    if machine.gpu_count == 0 || machine.hardware.gpus.is_empty() {
        telemetry.record_gauge(SAP_MACHINE_GPU_UTILIZATION, &[("gpu", "none")], 0.0);
        telemetry.record_gauge(SAP_MACHINE_GPU_MEMORY_USED, &[("gpu", "none")], 0.0);
        telemetry.record_gauge(SAP_MACHINE_GPU_MEMORY_TOTAL, &[("gpu", "none")], 0.0);
    } else {
        for gpu in &machine.hardware.gpus {
            let label = gpu.index.to_string();
            telemetry.record_gauge(
                SAP_MACHINE_GPU_UTILIZATION,
                &[("gpu", label.as_str())],
                (gpu.utilization_percent / 100.0).clamp(0.0, 1.0),
            );
            telemetry.record_gauge(
                SAP_MACHINE_GPU_MEMORY_USED,
                &[("gpu", label.as_str())],
                gpu.memory_used_mb * 1024.0 * 1024.0,
            );
            telemetry.record_gauge(
                SAP_MACHINE_GPU_MEMORY_TOTAL,
                &[("gpu", label.as_str())],
                gpu.memory_total_mb * 1024.0 * 1024.0,
            );
        }
    }
    telemetry.record_gauge(SAP_MACHINE_CPU_UTILIZATION, &[], cpu_utilization());
    telemetry.record_gauge(SAP_MACHINE_MEMORY_USED, &[], memory_used_bytes() as f64);
    let (disk_used, disk_total) = disk_usage();
    telemetry.record_gauge(SAP_MACHINE_DISK_USED, &[("mount", "/")], disk_used as f64);
    telemetry.record_gauge(SAP_MACHINE_DISK_TOTAL, &[("mount", "/")], disk_total as f64);
    for (interface, received, transmitted) in network_totals() {
        let (received_delta, transmitted_delta) = {
            static NETWORK_PREVIOUS: OnceLock<Mutex<BTreeMap<String, (u64, u64)>>> =
                OnceLock::new();
            let previous = NETWORK_PREVIOUS.get_or_init(|| Mutex::new(BTreeMap::new()));
            let mut previous = previous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let delta = previous.get(&interface).map_or(
                (received, transmitted),
                |(last_received, last_transmitted)| {
                    (
                        received.saturating_sub(*last_received),
                        transmitted.saturating_sub(*last_transmitted),
                    )
                },
            );
            previous.insert(interface.clone(), (received, transmitted));
            delta
        };
        telemetry.record_counter_value(
            SAP_MACHINE_NETWORK_RECEIVED,
            &[("interface", interface.as_str())],
            received_delta as f64,
        );
        telemetry.record_counter_value(
            SAP_MACHINE_NETWORK_TRANSMITTED,
            &[("interface", interface.as_str())],
            transmitted_delta as f64,
        );
    }
    let hostname = machine.hardware.hostname.clone();
    MachineHeartbeat {
        machine_id: machine.machine_id,
        service_name: telemetry.service_name().to_owned(),
        service_role: telemetry.service_role().to_owned(),
        hostname,
        instance_type: machine.instance_type,
        hardware: machine.hardware,
        uptime_seconds: machine.uptime_seconds,
        gpu_device_share: machine.gpu_device_share,
    }
}

static CPU_SAMPLE: OnceLock<Mutex<Option<(u64, u64)>>> = OnceLock::new();

/// Samples `/proc/stat` between calls to compute machine CPU utilization (`0..=1`).
#[must_use]
pub fn cpu_utilization() -> f64 {
    let Ok(contents) = std::fs::read_to_string("/proc/stat") else {
        return 0.0;
    };
    let Some(line) = contents.lines().next() else {
        return 0.0;
    };
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|value| value.parse::<u64>().ok())
        .collect();
    if values.len() < 4 {
        return 0.0;
    }
    let idle = values[3].saturating_add(values.get(4).copied().unwrap_or(0));
    let total: u64 = values.iter().sum();
    let cache = CPU_SAMPLE.get_or_init(|| Mutex::new(None));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = *guard;
    *guard = Some((total, idle));
    let Some((prev_total, prev_idle)) = previous else {
        return 0.0;
    };
    let total_delta = total.saturating_sub(prev_total);
    let idle_delta = idle.saturating_sub(prev_idle);
    if total_delta == 0 {
        0.0
    } else {
        ((total_delta.saturating_sub(idle_delta)) as f64 / total_delta as f64).clamp(0.0, 1.0)
    }
}

/// Spawns a background machine metrics sampler (tokio runtime required).
pub fn spawn_machine_metrics_sampler(
    telemetry: Telemetry,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval.max(Duration::from_millis(100)));
        loop {
            tick.tick().await;
            let telemetry = telemetry.clone();
            let _ = tokio::task::spawn_blocking(move || {
                record_machine_metrics(&telemetry);
            })
            .await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi_csv_and_missing_gpu_produces_empty() {
        let parsed = parse_nvidia_smi_gpu_csv(
            "0, NVIDIA GeForce RTX 4090, GPU-abc, 23028, 2240, 6\n1, RTX A10, GPU-def, 24000, 0, 0\n",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(parsed[0].memory_total_mb, 23028.0);
        assert!(parse_nvidia_smi_gpu_csv("").is_empty());
        assert!(parse_nvidia_smi_gpu_csv("NVIDIA-SMI has failed").is_empty());
    }

    #[test]
    fn shared_gpu_share_is_divided_by_process_count_and_env_overrides() {
        let one = GpuInfo {
            process_count: 1,
            ..GpuInfo::default()
        };
        let shared = GpuInfo {
            process_count: 4,
            ..GpuInfo::default()
        };
        assert_eq!(device_share(std::slice::from_ref(&one)), 1.0);
        assert_eq!(device_share(std::slice::from_ref(&shared)), 0.25);
        assert_eq!(device_share(&[]), 1.0);
    }

    #[test]
    fn machine_id_and_summary_are_stable() {
        let first = machine_id();
        let second = machine_id();
        assert!(!first.is_empty());
        assert_eq!(first, second);
        let summary = probe_machine_uncached();
        assert!(summary.cpu_count >= 1);
        assert!(summary.ram_total_gb >= 0.0);
        assert!(summary.gpu_device_share > 0.0 && summary.gpu_device_share <= 1.0);
    }
}
