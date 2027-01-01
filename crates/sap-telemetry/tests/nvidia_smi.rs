//! Real `nvidia-smi` validation, gated to run when a GPU and CUDA toolkit exist.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sap_telemetry::machine::{
    device_share, parse_nvidia_smi_gpu_csv, probe_gpus, probe_machine_uncached,
};

fn nvidia_smi_output() -> Option<String> {
    let output = Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,uuid,memory.total,memory.used,utilization.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn nvcc_available() -> bool {
    Command::new("nvcc")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

const CUDA_SOURCE: &str = r#"
#include <cuda_runtime.h>
#include <cstdio>
#include <cstdlib>
#include <unistd.h>

__global__ void burn(float *out, int iters) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    float v = (float)i * 0.001f;
    for (int k = 0; k < iters; ++k) {
        v = v * 1.000001f + 0.5f;
    }
    if (threadIdx.x == 0 && blockIdx.x == 0) {
        out[0] = v;
    }
}

int main(int argc, char **argv) {
    int sleep_ms = argc > 1 ? atoi(argv[1]) : 0;
    int iters = argc > 2 ? atoi(argv[2]) : 2000000;
    float *device = nullptr;
    if (cudaMalloc(&device, sizeof(float) * 1024) != cudaSuccess) {
        return 2;
    }
    cudaEvent_t start, stop;
    cudaEventCreate(&start);
    cudaEventCreate(&stop);
    cudaEventRecord(start);
    burn<<<256, 256>>>(device, iters);
    cudaEventRecord(stop);
    cudaEventSynchronize(stop);
    float ms = 0.0f;
    cudaEventElapsedTime(&ms, start, stop);
    printf("gpu_ms=%.3f\n", ms);
    fflush(stdout);
    if (sleep_ms > 0) {
        usleep((useconds_t)sleep_ms * 1000);
    }
    cudaFree(device);
    return 0;
}
"#;

fn compile_cuda_workload() -> Option<std::path::PathBuf> {
    if !nvcc_available() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("sap-cuda-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let source = dir.join("probe.cu");
    let binary = dir.join("probe");
    std::fs::write(&source, CUDA_SOURCE).ok()?;
    let status = Command::new("nvcc")
        .args(["-O2", "-o"])
        .arg(&binary)
        .arg(&source)
        .status()
        .ok()?;
    status.success().then_some(binary)
}

#[test]
fn nvidia_smi_probe_matches_live_command() {
    let Some(raw) = nvidia_smi_output() else {
        eprintln!("skipped: nvidia-smi is unavailable on this host");
        return;
    };
    let parsed = parse_nvidia_smi_gpu_csv(&raw);
    let probed = probe_gpus();
    assert!(
        !probed.is_empty(),
        "nvidia-smi reported GPUs but probe was empty"
    );
    assert_eq!(probed.len(), parsed.len());
    for (live, probed) in parsed.iter().zip(probed.iter()) {
        assert_eq!(live.index, probed.index);
        assert_eq!(live.name, probed.name);
        assert_eq!(live.uuid, probed.uuid);
        assert!((live.memory_total_mb - probed.memory_total_mb).abs() <= 1.0);
        assert!((live.memory_used_mb - probed.memory_used_mb).abs() <= 16.0);
        assert!((live.utilization_percent - probed.utilization_percent).abs() <= 5.0);
    }
    let machine = probe_machine_uncached();
    assert_eq!(machine.gpu_count as usize, probed.len());
    assert!((0.0..=1.0).contains(&machine.gpu_device_share));
    assert!(machine.gpu_memory_total_gb >= machine.gpu_memory_used_gb);
    eprintln!(
        "nvidia-smi validation: {} GPU(s), {:.2} GB total, {:.2} GB used, device_share={:.3}",
        machine.gpu_count,
        machine.gpu_memory_total_gb,
        machine.gpu_memory_used_gb,
        machine.gpu_device_share
    );
}

#[test]
fn nvidia_smi_validates_measured_gpu_time_and_shared_device() {
    if nvidia_smi_output().is_none() {
        eprintln!("skipped: nvidia-smi is unavailable on this host");
        return;
    }
    let Some(binary) = compile_cuda_workload() else {
        eprintln!("skipped: nvcc is unavailable; nvidia-smi probe validation ran separately");
        return;
    };
    let started = Instant::now();
    let output = Command::new(&binary)
        .args(["0", "4000000"])
        .output()
        .expect("run CUDA workload");
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        output.status.success(),
        "CUDA workload failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let gpu_ms: f64 = text
        .lines()
        .find_map(|line| line.strip_prefix("gpu_ms="))
        .and_then(|value| value.trim().parse().ok())
        .expect("gpu_ms output");
    assert!(gpu_ms > 0.0, "CUDA event measured no GPU execution");
    assert!(
        gpu_ms <= wall_ms + 50.0,
        "CUDA GPU time {gpu_ms}ms must not exceed wall time {wall_ms}ms"
    );
    let machine = probe_machine_uncached();
    let shared_after_single = machine.gpu_device_share;
    eprintln!(
        "CUDA validation: measured GPU execution {gpu_ms:.3} ms, wall {wall_ms:.1} ms, nvidia-smi device_share={shared_after_single:.3}"
    );

    // Two live CUDA contexts on the same device should be detected as sharing it.
    let mut first = Command::new(&binary)
        .args(["1200", "1"])
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn first CUDA context");
    let mut second = Command::new(&binary)
        .args(["1200", "1"])
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn second CUDA context");
    std::thread::sleep(Duration::from_millis(300));
    let gpus = probe_gpus();
    let share = device_share(&gpus);
    let processes: u32 = gpus.iter().map(|gpu| gpu.process_count).max().unwrap_or(0);
    eprintln!(
        "shared GPU validation: nvidia-smi reported {processes} compute process(es), computed device_share={share:.3}"
    );
    if processes > 1 {
        assert!(share <= 0.5 + 1e-9, "shared GPU must divide device share");
    }
    let _ = first.kill();
    let _ = second.kill();
    let _ = first.wait();
    let _ = second.wait();
    let _ = std::fs::remove_dir_all(
        binary
            .parent()
            .unwrap_or_else(|| std::path::Path::new("/tmp")),
    );
}
