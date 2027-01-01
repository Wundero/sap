//! Server-side telemetry lifecycle: exporters, durable minute summaries and queue gauges.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use sap_store::Store;
use sap_telemetry::{
    MinuteSummary, Telemetry, TelemetryConfig, install_global, spec::SAP_WORKER_STAGE_DURATION,
};

use crate::shutdown::{Shutdown, wait_for_drain};

/// Installs the process telemetry, starts configured exporters and returns the handle.
#[must_use]
pub fn init(role: &str) -> Telemetry {
    let telemetry = install_global(TelemetryConfig::from_env("sap-server", role));
    telemetry.start_exporters();
    telemetry
}

/// Records one worker stage duration histogram sample.
pub fn record_stage(stage: &str, started: Instant, ok: bool) {
    sap_telemetry::record_duration(
        SAP_WORKER_STAGE_DURATION,
        &[
            ("stage", stage),
            ("status", if ok { "ok" } else { "error" }),
        ],
        started.elapsed(),
    );
}

/// Stage timer that records an error outcome if dropped before completion.
pub struct StageTimer {
    stage: &'static str,
    started: Instant,
    finished: bool,
    span: Option<sap_telemetry::Span>,
}

/// Starts a stage timer.
#[must_use]
pub fn start_stage(stage: &'static str) -> StageTimer {
    let mut span =
        sap_telemetry::start_span(&format!("stage {stage}"), sap_telemetry::SpanKind::Internal);
    span.add_attribute("sap.worker.stage", stage);
    StageTimer {
        stage,
        started: Instant::now(),
        finished: false,
        span: Some(span),
    }
}

impl StageTimer {
    /// Finishes the stage as successful.
    pub fn ok(mut self) {
        self.finish(true);
    }

    /// Finishes the stage as failed.
    pub fn error(mut self) {
        self.finish(false);
    }

    fn finish(&mut self, ok: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        record_stage(self.stage, self.started, ok);
        if let Some(span) = self.span.take() {
            span.end(if ok {
                sap_telemetry::SpanStatus::Ok
            } else {
                sap_telemetry::SpanStatus::Error
            });
        }
    }
}

impl Drop for StageTimer {
    fn drop(&mut self) {
        self.finish(false);
    }
}

type SummaryKey = (String, i64, String, String);

fn summary_key(row: &MinuteSummary) -> SummaryKey {
    (
        row.replica_id.clone(),
        row.minute,
        row.metric.clone(),
        row.labels_key.clone(),
    )
}

/// Persists minute summaries to Postgres until shutdown, retaining failed batches for retry.
pub async fn run_performance_persister(store: Store, telemetry: Telemetry, shutdown: Shutdown) {
    let mut receiver = shutdown.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.tick().await;
    let mut pending: BTreeMap<SummaryKey, MinuteSummary> = BTreeMap::new();
    loop {
        tokio::select! {
            biased;
            () = wait_for_drain(&mut receiver) => break,
            _ = tick.tick() => {
                for row in telemetry.take_minute_summaries() {
                    pending.insert(summary_key(&row), row);
                }
                while pending.len() > 20_000 {
                    pending.pop_first();
                }
                if pending.is_empty() {
                    continue;
                }
                let rows: Vec<MinuteSummary> = pending.values().cloned().collect();
                match store.upsert_performance_summaries(&rows).await {
                    Ok(()) => pending.clear(),
                    Err(error) => {
                        tracing::warn!(%error, pending = pending.len(), "performance summary flush failed; will retry");
                    }
                }
            }
        }
    }
    for row in telemetry.take_minute_summaries() {
        pending.insert(summary_key(&row), row);
    }
    if !pending.is_empty() {
        let rows: Vec<MinuteSummary> = pending.values().cloned().collect();
        if let Err(error) = tokio::time::timeout(
            Duration::from_secs(2),
            store.upsert_performance_summaries(&rows),
        )
        .await
        {
            tracing::warn!(%error, "final performance summary flush timed out");
        }
    }
}

/// Samples queue depth and oldest pending age into gauges until shutdown.
pub async fn run_queue_sampler(store: Store, telemetry: Telemetry, shutdown: Shutdown) {
    let mut receiver = shutdown.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    tick.tick().await;
    let mut previous: std::collections::BTreeSet<(String, String)> =
        std::collections::BTreeSet::new();
    loop {
        tokio::select! {
            biased;
            () = wait_for_drain(&mut receiver) => return,
            _ = tick.tick() => {
                match store.queue_depths().await {
                    Ok(depths) => {
                        let current: std::collections::BTreeSet<(String, String)> = depths
                            .iter()
                            .map(|depth| (depth.queue.clone(), depth.work_kind.clone()))
                            .collect();
                        for (queue, work_kind) in previous.difference(&current) {
                            for state in ["pending", "leased"] {
                                telemetry.record_gauge(
                                    sap_telemetry::spec::SAP_JOBS_QUEUE_DEPTH,
                                    &[
                                        ("queue", queue.as_str()),
                                        ("work_kind", work_kind.as_str()),
                                        ("state", state),
                                    ],
                                    0.0,
                                );
                            }
                            telemetry.record_gauge(
                                sap_telemetry::spec::SAP_JOBS_QUEUE_OLDEST_AGE,
                                &[
                                    ("queue", queue.as_str()),
                                    ("work_kind", work_kind.as_str()),
                                ],
                                0.0,
                            );
                        }
                        sap_store::record_queue_depths(&telemetry, &depths);
                        previous = current;
                    }
                    Err(error) => tracing::warn!(%error, "queue depth sampling failed"),
                }
            }
        }
    }
}

/// Derives a stable low-cardinality model label from an internal service URL.
#[must_use]
pub fn model_name_from_url(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .split(':')
        .next()
        .unwrap_or(url)
        .to_owned()
}

/// Periodically records machine metrics and durable heartbeats, reconciling the
/// current machine/hour uptime so attributed plus idle equals uptime.
pub async fn run_machine_heartbeat(
    store: Store,
    telemetry: Telemetry,
    shutdown: Shutdown,
    interval: Duration,
) {
    let mut receiver = shutdown.subscribe();
    let interval = interval.max(Duration::from_secs(1));
    let mut tick = tokio::time::interval(interval);
    tick.tick().await;
    loop {
        let heartbeat = {
            let telemetry = telemetry.clone();
            tokio::task::spawn_blocking(move || sap_telemetry::record_machine_metrics(&telemetry))
                .await
                .unwrap_or_else(|_| {
                    sap_telemetry::MachineHeartbeat::from_probe("sap-server", "api+worker")
                })
        };
        let record = sap_store::MachineHeartbeatRecord {
            machine_id: heartbeat.machine_id.clone(),
            service_name: heartbeat.service_name,
            service_role: heartbeat.service_role,
            hostname: heartbeat.hostname,
            instance_type: heartbeat.instance_type,
            hardware: serde_json::to_value(&heartbeat.hardware)
                .unwrap_or_else(|_| serde_json::json!({})),
            uptime_seconds: heartbeat.uptime_seconds,
            gpu_device_share: heartbeat.gpu_device_share,
            observed_at: None,
        };
        if let Err(error) = store.record_machine_heartbeat(&record).await {
            tracing::warn!(%error, "machine heartbeat failed");
        }
        let hour_start = chrono::Utc::now().format("%Y-%m-%dT%H:00:00Z").to_string();
        if let Err(error) = store
            .reconcile_machine_hour(&record.machine_id, &hour_start)
            .await
        {
            tracing::warn!(%error, "machine hour reconciliation failed");
        }
        tokio::select! {
            biased;
            () = wait_for_drain(&mut receiver) => break,
            _ = tick.tick() => {}
        }
    }
}
