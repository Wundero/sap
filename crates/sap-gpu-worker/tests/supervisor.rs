//! Integration tests for GPU child supervision, crash recovery, and batch isolation.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sap_gpu_worker::{
    ChildCommand, Clip, ClipPolicy, GpuSupervisor, GpuTranscriber, IsolationMode, ModelSpec,
    SupervisorConfig,
};
use sap_processing::{AudioInput, TranscribePolicy, Transcriber as _, pcm16k_to_wav};
use tempfile::TempDir;

fn child_command(log: &Path, extra_args: &[&str]) -> ChildCommand {
    let mut args = vec!["--log".to_owned(), log.display().to_string()];
    args.extend(extra_args.iter().map(|arg| (*arg).to_owned()));
    ChildCommand::new(env!("CARGO_BIN_EXE_sap-gpu-test-child"), args)
}

fn config(log: &Path, extra_args: &[&str]) -> SupervisorConfig {
    let mut config = SupervisorConfig::new(child_command(log, extra_args));
    config.load_timeout = Duration::from_secs(5);
    config.transcribe_timeout = Duration::from_secs(5);
    config.max_consecutive_crashes = 10;
    config.max_clip_crashes = 2;
    config.restart_backoff = Duration::ZERO;
    config
}

fn spec() -> ModelSpec {
    ModelSpec {
        id: "asr".into(),
        version: "1.0.0".into(),
        precision: "q4_k_m".into(),
        architecture: Some("qwen3_asr".into()),
        weights_path: PathBuf::from("/models/asr.gguf"),
        backend: "fake".into(),
        device: None,
        gpu_memory_mb: Some(1024),
    }
}

fn clip(bytes: &[u8]) -> Clip {
    Clip {
        audio: bytes.to_vec(),
        policy: ClipPolicy {
            language: Some("en".into()),
            ..ClipPolicy::default()
        },
    }
}

fn clip_text(transcript: &sap_domain::Transcript) -> &str {
    transcript.utterances[0].text.as_str()
}

fn log_text(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

fn log_count(log: &Path, needle: &str) -> usize {
    log_text(log)
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

fn started_pids(log: &Path) -> Vec<u32> {
    log_text(log)
        .lines()
        .filter_map(|line| line.strip_prefix("start pid="))
        .filter_map(|pid| pid.trim().parse().ok())
        .collect()
}

#[tokio::test]
async fn normal_batch_returns_transcripts() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    assert!(supervisor.health_snapshot().models["asr"].loaded);
    let results = supervisor
        .transcribe_batch("asr", vec![clip(b"one"), clip(b"two")])
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(clip_text(results[0].as_ref().unwrap()), "one");
    assert_eq!(clip_text(results[1].as_ref().unwrap()), "two");
    assert_eq!(
        log_count(&log, "batch asr 2"),
        1,
        "child must route the batch through Engine::transcribe_batch once"
    );
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.crashes_total, 0);
    assert_eq!(health.requests_total, 1);
    assert_eq!(health.batch_requests_total, 1);
    assert_eq!(health.clips_total, 2);
    assert_eq!(health.max_batch_clips, 2);
    let metrics = health.prometheus_text();
    assert!(metrics.contains("sap_gpu_healthy 1"), "{metrics}");
    assert!(
        metrics.contains(
            "sap_gpu_model_ready{model=\"asr\",version=\"1.0.0\",precision=\"q4_k_m\",backend=\"fake\"} 1"
        ),
        "{metrics}"
    );
    assert!(
        metrics.contains("sap_gpu_child_crashes_total 0"),
        "{metrics}"
    );
    assert!(
        metrics.contains("sap_gpu_batch_requests_total 1"),
        "{metrics}"
    );
    assert!(metrics.contains("sap_gpu_clips_total 2"), "{metrics}");
    assert!(metrics.contains("sap_gpu_batch_max_clips 2"), "{metrics}");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn gpu_transcriber_batches_valid_clips_and_isolates_decode_errors() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = Arc::new(GpuSupervisor::new(config(&log, &[])));
    supervisor.ensure_model(spec()).await.unwrap();
    let transcriber = GpuTranscriber::new(
        supervisor.clone(),
        "asr",
        "1.0.0",
        "q4_k_m",
        Some("asr@1.0.0".into()),
        &["en".to_owned()],
    );
    let first = pcm16k_to_wav(&vec![100_i16; 1600]).unwrap();
    let second = pcm16k_to_wav(&vec![200_i16; 1600]).unwrap();
    let invalid = b"not audio".to_vec();
    let clips = [
        AudioInput {
            bytes: &first,
            media_type: "audio/wav",
        },
        AudioInput {
            bytes: &invalid,
            media_type: "audio/wav",
        },
        AudioInput {
            bytes: &second,
            media_type: "audio/wav",
        },
    ];
    let results = transcriber
        .transcribe_batch(&clips, &TranscribePolicy::default())
        .await;
    assert_eq!(results.len(), 3);
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert!(
        results[1].is_err(),
        "invalid audio decode must fail only its slot"
    );
    assert!(results[2].is_ok(), "{:?}", results[2]);
    assert_eq!(
        log_count(&log, "batch asr 2"),
        1,
        "valid clips must travel in one child batch"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn child_kill_restarts_and_retries_clip() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    let transcript = supervisor
        .transcribe("asr", b"KILL_ONCE".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "ok");
    assert_eq!(log_count(&log, "action kill-once"), 2);
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.crashes_total, 1);
    assert_eq!(health.restarts_total, 1);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn aborted_child_restarts_and_retries_clip() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    let transcript = supervisor
        .transcribe("asr", b"ABORT_ONCE".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "ok");
    assert_eq!(log_count(&log, "action abort-once"), 2);
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.crashes_total, 1);
    assert_eq!(health.restarts_total, 1);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn batch_crash_retries_clips_individually_and_isolates_bad_clip() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    let results = supervisor
        .transcribe_batch("asr", vec![clip(b"ok"), clip(b"KILL"), clip(b"tail")])
        .await
        .unwrap();
    assert_eq!(clip_text(results[0].as_ref().unwrap()), "ok");
    let error = results[1].as_ref().unwrap_err();
    assert!(error.contains("crashed 2 times"), "{error}");
    assert_eq!(clip_text(results[2].as_ref().unwrap()), "tail");
    assert_eq!(log_count(&log, "action kill"), 2);
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.crashes_total, 2);
    assert_eq!(health.restarts_total, 2);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn clip_crashing_twice_is_failed_and_not_retried_again() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    let error = supervisor
        .transcribe("asr", b"TWICE".to_vec(), ClipPolicy::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("crashed 2 times"), "{error}");
    assert_eq!(log_count(&log, "action twice"), 2);
    let transcript = supervisor
        .transcribe("asr", b"after".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "after");
    assert_eq!(
        log_count(&log, "action twice"),
        2,
        "failed clip must not be retried on later work"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn hung_child_is_killed_and_retried() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let mut config = config(&log, &[]);
    config.transcribe_timeout = Duration::from_millis(100);
    let supervisor = GpuSupervisor::new(config);
    supervisor.ensure_model(spec()).await.unwrap();
    let transcript = supervisor
        .transcribe("asr", b"HANG_ONCE".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "ok");
    let health = supervisor.health_snapshot();
    assert_eq!(health.crashes_total, 1);
    assert_eq!(health.restarts_total, 1);
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 2);
    assert!(
        !Path::new("/proc").join(pids[0].to_string()).exists(),
        "hung child must be killed and reaped"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn timeout_sends_cancel_before_killing_and_retrying_child() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let mut config = config(&log, &[]);
    config.transcribe_timeout = Duration::from_millis(100);
    let supervisor = GpuSupervisor::new(config);
    supervisor.ensure_model(spec()).await.unwrap();
    let transcript = supervisor
        .transcribe("asr", b"CANCEL_ONCE".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "ok");
    assert_eq!(log_count(&log, "action cancel-once-enter"), 2);
    assert_eq!(log_count(&log, "action cancel-once-aborted"), 1);
    assert_eq!(log_count(&log, "action cancel-once-reuse"), 1);
    assert_eq!(started_pids(&log).len(), 2);
    let health = supervisor.health_snapshot();
    assert_eq!(health.crashes_total, 1);
    assert_eq!(health.restarts_total, 1);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn repeated_crashes_open_circuit_and_stop_spawning() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let mut config = config(&log, &[]);
    config.max_consecutive_crashes = 2;
    let supervisor = GpuSupervisor::new(config);
    supervisor.ensure_model(spec()).await.unwrap();
    let results = supervisor
        .transcribe_batch("asr", vec![clip(b"KILL")])
        .await
        .unwrap();
    assert!(results[0].is_err());
    let health = supervisor.health_snapshot();
    assert!(!health.healthy);
    assert_eq!(health.crashes_total, 2);
    assert_eq!(health.restarts_total, 1);
    assert_eq!(started_pids(&log).len(), 2);
    let metrics = health.prometheus_text();
    assert!(metrics.contains("sap_gpu_healthy 0"), "{metrics}");
    assert!(
        metrics.contains("sap_gpu_child_crashes_total 2"),
        "{metrics}"
    );
    assert!(
        metrics.contains("sap_gpu_child_restarts_total 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("sap_gpu_model_ready{model=\"asr\",version=\"1.0.0\",precision=\"q4_k_m\",backend=\"fake\"} 0"),
        "{metrics}"
    );
    let error = supervisor
        .transcribe_batch("asr", vec![clip(b"another")])
        .await
        .unwrap_err();
    assert!(matches!(error, sap_gpu_worker::GpuError::Unhealthy { .. }));
    assert_eq!(
        started_pids(&log).len(),
        2,
        "no further child may spawn after the circuit opens"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn restart_time_is_measured_and_crashed_child_is_gone() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--load-delay-ms", "60"]));
    supervisor.ensure_model(spec()).await.unwrap();
    assert_eq!(supervisor.health_snapshot().last_restart_seconds, None);
    let transcript = supervisor
        .transcribe("asr", b"KILL_ONCE".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "ok");
    let health = supervisor.health_snapshot();
    let restart = health.last_restart_seconds.unwrap();
    assert!(
        restart >= 0.05,
        "restart time {restart} did not include load"
    );
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 2);
    assert!(
        !Path::new("/proc").join(pids[0].to_string()).exists(),
        "crashed child must not remain running"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn per_model_isolation_gives_each_model_its_own_child() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let mut config = config(&log, &[]);
    config.isolation = IsolationMode::PerModel;
    let supervisor = GpuSupervisor::new(config);
    supervisor.ensure_model(spec()).await.unwrap();
    let mut second = spec();
    second.id = "second".into();
    second.weights_path = PathBuf::from("/models/second.gguf");
    supervisor.ensure_model(second).await.unwrap();
    assert_eq!(started_pids(&log).len(), 2);
    assert_eq!(log_count(&log, "load asr"), 1);
    assert_eq!(log_count(&log, "load second"), 1);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn child_exiting_before_ready_is_reported_and_reaped() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--exit-before-ready"]));
    let error = supervisor.ensure_model(spec()).await.unwrap_err();
    assert!(error.to_string().contains("exited before Ready"), "{error}");
    let health = supervisor.health_snapshot();
    assert_eq!(health.crashes_total, 1);
    assert_eq!(health.requests_total, 0);
    assert_eq!(health.failures_total, 0);
    assert!(!health.healthy || health.consecutive_crashes == 1);
    assert!(
        !health.models.contains_key("asr"),
        "never-loaded failed registration must not remain configured"
    );
    assert!(
        health
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains("exited before Ready"))
    );
    let error = supervisor
        .transcribe_batch("asr", vec![clip(b"x")])
        .await
        .unwrap_err();
    assert!(matches!(error, sap_gpu_worker::GpuError::UnknownModel(_)));
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 1);
    assert!(!Path::new("/proc").join(pids[0].to_string()).exists());
}

#[tokio::test]
async fn child_exiting_during_load_is_reported_and_reaped() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--exit-on-load"]));
    let error = supervisor.ensure_model(spec()).await.unwrap_err();
    assert!(error.to_string().contains("transport"), "{error}");
    let health = supervisor.health_snapshot();
    assert_eq!(health.crashes_total, 1);
    assert!(
        !health.models.contains_key("asr"),
        "never-loaded failed registration must be removed"
    );
    assert!(health.last_error.is_some());
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 1);
    assert!(!Path::new("/proc").join(pids[0].to_string()).exists());
}

#[tokio::test]
async fn loaded_response_missing_model_restores_state_and_stops_child() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--omit-model-id", "second"]));
    supervisor.ensure_model(spec()).await.unwrap();
    let mut second = spec();
    second.id = "second".into();
    second.weights_path = PathBuf::from("/models/second.gguf");
    let error = supervisor.ensure_model(second).await.unwrap_err();
    assert!(
        error.to_string().contains("did not report loaded model"),
        "{error}"
    );
    let health = supervisor.health_snapshot();
    assert!(!health.models["asr"].loaded);
    assert!(
        !health.models.contains_key("second"),
        "failed never-loaded model must not remain registered"
    );
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 1);
    assert!(!Path::new("/proc").join(pids[0].to_string()).exists());
    assert_eq!(supervisor.health_snapshot().crashes_total, 1);

    supervisor.ensure_model(spec()).await.unwrap();
    assert!(supervisor.health_snapshot().models["asr"].loaded);
    assert_eq!(log_count(&log, "load asr"), 2);
    assert_eq!(
        log_count(&log, "load second"),
        1,
        "failed model must be restored out of the child load set"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn normal_per_clip_error_updates_health_without_crash_or_double_count() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    let results = supervisor
        .transcribe_batch("asr", vec![clip(b"ok"), clip(b"ERROR")])
        .await
        .unwrap();
    assert_eq!(clip_text(results[0].as_ref().unwrap()), "ok");
    assert_eq!(results[1].as_ref().unwrap_err(), "fake transcribe error");
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.crashes_total, 0);
    assert_eq!(health.failures_total, 1);
    assert_eq!(health.requests_total, 1);
    assert!(health.models["asr"].loaded);
    assert_eq!(
        health.models["asr"].last_error.as_deref(),
        Some("fake transcribe error")
    );

    let transcript = supervisor
        .transcribe("asr", b"after".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "after");
    let health = supervisor.health_snapshot();
    assert_eq!(health.requests_total, 2);
    assert_eq!(health.failures_total, 1);
    assert_eq!(health.models["asr"].last_error, None);

    let error = supervisor
        .transcribe("asr", b"ERROR".to_vec(), ClipPolicy::default())
        .await
        .unwrap_err();
    assert!(matches!(error, sap_gpu_worker::GpuError::Clip(_)));
    let health = supervisor.health_snapshot();
    assert_eq!(health.requests_total, 3);
    assert_eq!(health.failures_total, 2);
    assert_eq!(health.crashes_total, 0);
    assert!(health.models["asr"].loaded);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn unload_releases_shared_and_per_model_children_and_updates_health() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &[]));
    supervisor.ensure_model(spec()).await.unwrap();
    let mut second = spec();
    second.id = "second".into();
    second.weights_path = PathBuf::from("/models/second.gguf");
    supervisor.ensure_model(second.clone()).await.unwrap();
    assert_eq!(started_pids(&log).len(), 1);

    supervisor.unload_model("asr").await.unwrap();
    assert_eq!(log_count(&log, "unload asr"), 1);
    let health = supervisor.health_snapshot();
    assert!(!health.models["asr"].loaded);
    assert!(health.models["second"].loaded);
    assert!(matches!(
        supervisor
            .transcribe_batch("asr", vec![clip(b"x")])
            .await
            .unwrap_err(),
        sap_gpu_worker::GpuError::ModelNotLoaded(_)
    ));
    let transcript = supervisor
        .transcribe("second", b"still".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "still");
    assert_eq!(started_pids(&log).len(), 1);

    supervisor.unload_model("second").await.unwrap();
    assert_eq!(log_count(&log, "unload second"), 1);
    assert!(!supervisor.health_snapshot().models["second"].loaded);
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 1);
    assert!(!Path::new("/proc").join(pids[0].to_string()).exists());
    supervisor.shutdown().await;

    let temp = TempDir::new().unwrap();
    let log = temp.path().join("per-model.log");
    let mut config = config(&log, &[]);
    config.isolation = IsolationMode::PerModel;
    let supervisor = GpuSupervisor::new(config);
    supervisor.ensure_model(spec()).await.unwrap();
    supervisor.ensure_model(second).await.unwrap();
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 2);
    supervisor.unload_model("asr").await.unwrap();
    assert!(!supervisor.health_snapshot().models["asr"].loaded);
    assert!(supervisor.health_snapshot().models["second"].loaded);
    assert!(!Path::new("/proc").join(pids[0].to_string()).exists());
    let transcript = supervisor
        .transcribe("second", b"other".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "other");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn failed_restart_below_threshold_reloads_on_next_transcribe_and_records_crashes() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let mut config = config(&log, &["--exit-on-load-once"]);
    config.max_consecutive_crashes = 5;
    let supervisor = GpuSupervisor::new(config);
    supervisor.ensure_model(spec()).await.unwrap();
    let error = supervisor
        .transcribe("asr", b"KILL_ONCE".to_vec(), ClipPolicy::default())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("transport")
            || error.to_string().contains("restart")
            || error.to_string().contains("closed stdout"),
        "{error}"
    );
    let health = supervisor.health_snapshot();
    assert!(health.healthy, "below threshold should keep circuit closed");
    assert_eq!(health.consecutive_crashes, 2);
    assert_eq!(health.crashes_total, 2);
    assert!(!health.models["asr"].loaded);

    let transcript = supervisor
        .transcribe("asr", b"recovered".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "recovered");
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.consecutive_crashes, 0);
    assert!(health.models["asr"].loaded);
    assert_eq!(log_count(&log, "load asr"), 3);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn unload_child_error_clears_state_and_health_without_retry_loop() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--fail-unload"]));
    supervisor.ensure_model(spec()).await.unwrap();
    let error = supervisor.unload_model("asr").await.unwrap_err();
    assert!(error.to_string().contains("fake unload failure"), "{error}");
    let health = supervisor.health_snapshot();
    assert!(!health.models["asr"].loaded);
    assert_eq!(
        health.models["asr"].last_error.as_deref(),
        Some("fake unload failure")
    );
    assert_eq!(log_count(&log, "unload asr"), 1);
    supervisor.unload_model("asr").await.unwrap();
    assert_eq!(
        log_count(&log, "unload asr"),
        1,
        "cleared unload state must not send another unload for the same model"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn unexpected_load_response_sets_model_last_error_and_stops_child() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--bad-load-response"]));
    let error = supervisor.ensure_model(spec()).await.unwrap_err();
    assert!(
        error.to_string().contains("unexpected child response"),
        "{error}"
    );
    let health = supervisor.health_snapshot();
    assert!(!health.models.contains_key("asr"));
    assert!(
        health
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains("unexpected child response"))
    );
    assert_eq!(health.crashes_total, 1);
    let error = supervisor
        .transcribe_batch("asr", vec![clip(b"x")])
        .await
        .unwrap_err();
    assert!(matches!(error, sap_gpu_worker::GpuError::UnknownModel(_)));
    supervisor.shutdown().await;
}

#[tokio::test]
async fn shared_child_crash_loading_second_model_restarts_and_reloads_first() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--exit-on-load-id", "second"]));
    supervisor.ensure_model(spec()).await.unwrap();
    let first_pid = started_pids(&log)[0];
    let mut second = spec();
    second.id = "second".into();
    second.weights_path = PathBuf::from("/models/second.gguf");
    let error = supervisor.ensure_model(second).await.unwrap_err();
    assert!(error.to_string().contains("loading 'second'"), "{error}");
    let health = supervisor.health_snapshot();
    assert!(health.healthy);
    assert_eq!(health.crashes_total, 1);
    assert!(health.models["asr"].loaded);
    assert!(
        !health.models.contains_key("second"),
        "failed second model registration must be removed"
    );
    assert_eq!(log_count(&log, "load asr"), 2);
    assert_eq!(log_count(&log, "load second"), 1);
    let pids = started_pids(&log);
    assert_eq!(pids.len(), 2);
    assert!(!Path::new("/proc").join(first_pid.to_string()).exists());
    let transcript = supervisor
        .transcribe("asr", b"alive".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "alive");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn failed_same_id_version_upgrade_crash_keeps_old_health_and_snapshot_usable() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = Arc::new(GpuSupervisor::new(config(
        &log,
        &["--exit-on-load-version", "2.0.0"],
    )));
    supervisor.ensure_model(spec()).await.unwrap();
    let old_transcriber = GpuTranscriber::new(
        supervisor.clone(),
        "asr",
        "1.0.0",
        "q4_k_m",
        Some("asr@1.0.0".into()),
        &["en".to_owned()],
    );
    let mut upgraded = spec();
    upgraded.version = "2.0.0".into();
    upgraded.weights_path = PathBuf::from("/models/asr-v2.gguf");
    let error = supervisor.ensure_model(upgraded).await.unwrap_err();
    assert!(
        error.to_string().contains("crashed") || error.to_string().contains("transport"),
        "{error}"
    );
    let health = supervisor.health_snapshot();
    assert_eq!(health.models["asr"].version, "1.0.0");
    assert_eq!(health.models["asr"].precision, "q4_k_m");
    assert!(health.models["asr"].loaded);
    let wav = pcm16k_to_wav(&[0_i16; 1600]).unwrap();
    old_transcriber
        .transcribe(
            AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            },
            &TranscribePolicy::default(),
        )
        .await
        .unwrap();
    supervisor.shutdown().await;
}

#[tokio::test]
async fn failed_same_id_version_upgrade_error_keeps_old_health() {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("child.log");
    let supervisor = GpuSupervisor::new(config(&log, &["--error-on-load-version", "2.0.0"]));
    supervisor.ensure_model(spec()).await.unwrap();
    let mut upgraded = spec();
    upgraded.version = "2.0.0".into();
    upgraded.weights_path = PathBuf::from("/models/asr-v2.gguf");
    let error = supervisor.ensure_model(upgraded).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("fake load error for version 2.0.0"),
        "{error}"
    );
    let health = supervisor.health_snapshot();
    assert_eq!(health.models["asr"].version, "1.0.0");
    assert_eq!(health.models["asr"].precision, "q4_k_m");
    assert!(health.models["asr"].loaded);
    let transcript = supervisor
        .transcribe("asr", b"still-old".to_vec(), ClipPolicy::default())
        .await
        .unwrap();
    assert_eq!(clip_text(&transcript), "still-old");
    supervisor.shutdown().await;
}
