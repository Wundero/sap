//! Small comparison harness for in-process and sidecar transcriber latency, memory,
//! and concurrency.

use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::{AudioInput, TranscribePolicy, Transcriber};

/// One timed transcription sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkSample {
    /// Zero-based request index within the run.
    pub request: usize,
    /// Wall-clock latency in milliseconds.
    pub latency_ms: u64,
    /// Whether the request produced a transcript.
    pub ok: bool,
    /// Failure text when `ok` is false.
    pub error: Option<String>,
}

/// Aggregate result of a benchmark run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkReport {
    /// Label supplied by the caller, usually the backend/model name.
    pub name: String,
    /// Number of requests attempted.
    pub requests: usize,
    /// Number of requests that succeeded.
    pub succeeded: usize,
    /// Maximum in-flight requests requested.
    pub concurrency: usize,
    /// Total wall time for the whole batch.
    pub elapsed_ms: u64,
    /// Minimum successful latency.
    pub min_ms: u64,
    /// Mean successful latency.
    pub mean_ms: f64,
    /// 95th percentile successful latency.
    pub p95_ms: u64,
    /// Peak resident set size in KiB from `/proc/self/status`, when available.
    pub peak_rss_kib: Option<u64>,
    /// Per-request results.
    pub samples: Vec<BenchmarkSample>,
}

/// Runs `requests` transcriptions with bounded concurrency and measures latency/memory.
///
/// The RSS reading is process-wide, so compare runs from separate processes for a clean
/// model-vs-model memory number.
pub async fn benchmark_transcriber(
    name: impl Into<String>,
    transcriber: Arc<dyn Transcriber>,
    audio: &[u8],
    media_type: &str,
    policy: &TranscribePolicy,
    requests: usize,
    concurrency: usize,
) -> BenchmarkReport {
    let concurrency = concurrency.max(1);
    let started = Instant::now();
    let semaphore = Arc::new(tokio::sync::Semaphore::new(concurrency));
    let mut tasks = tokio::task::JoinSet::new();
    for request in 0..requests {
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("benchmark semaphore is open");
        let transcriber = transcriber.clone();
        let bytes = audio.to_vec();
        let media_type = media_type.to_owned();
        let policy = policy.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let request_started = Instant::now();
            let result = transcriber
                .transcribe(
                    AudioInput {
                        bytes: &bytes,
                        media_type: &media_type,
                    },
                    &policy,
                )
                .await;
            BenchmarkSample {
                request,
                latency_ms: u64::try_from(request_started.elapsed().as_millis())
                    .unwrap_or(u64::MAX),
                ok: result.is_ok(),
                error: result.err().map(|error| error.to_string()),
            }
        });
    }
    let mut samples = Vec::with_capacity(requests);
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(sample) => samples.push(sample),
            Err(error) => {
                let index = samples.len();
                samples.push(BenchmarkSample {
                    request: index,
                    latency_ms: 0,
                    ok: false,
                    error: Some(format!("benchmark task failed: {error}")),
                });
            }
        }
    }
    samples.sort_by_key(|sample| sample.request);
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut latencies: Vec<u64> = samples
        .iter()
        .filter(|sample| sample.ok)
        .map(|sample| sample.latency_ms)
        .collect();
    latencies.sort_unstable();
    let succeeded = latencies.len();
    let min_ms = latencies.first().copied().unwrap_or(0);
    let mean_ms = if succeeded == 0 {
        0.0
    } else {
        latencies.iter().map(|value| *value as f64).sum::<f64>() / succeeded as f64
    };
    let p95_index = ((succeeded as f64) * 0.95).ceil() as usize;
    let p95_ms = latencies
        .get(p95_index.saturating_sub(1).min(succeeded.saturating_sub(1)))
        .copied()
        .unwrap_or(0);
    BenchmarkReport {
        name: name.into(),
        requests,
        succeeded,
        concurrency,
        elapsed_ms,
        min_ms,
        mean_ms,
        p95_ms,
        peak_rss_kib: peak_rss_kib(),
        samples,
    }
}

fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

/// Formats a markdown table row for comparing benchmark reports.
#[must_use]
pub fn report_row(report: &BenchmarkReport) -> String {
    format!(
        "| {} | {} | {} | {} | {:.1} | {} | {} | {} |",
        report.name,
        report.concurrency,
        report.succeeded,
        report.requests,
        report.mean_ms,
        report.p95_ms,
        report.elapsed_ms,
        report.peak_rss_kib.map_or_else(
            || "n/a".into(),
            |kib| format!("{:.1} MiB", kib as f64 / 1024.0)
        )
    )
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use sap_domain::{Transcript, TranscriptStatus};

    use std::time::Duration;

    use super::*;
    use crate::TranscribeError;

    struct FixedTranscriber {
        delay: Duration,
        fail: bool,
    }

    #[async_trait]
    impl Transcriber for FixedTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            tokio::time::sleep(self.delay).await;
            if self.fail {
                return Err(TranscribeError::new("fake failure"));
            }
            Ok(Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn benchmark_records_latency_and_failures() {
        let transcriber: Arc<dyn Transcriber> = Arc::new(FixedTranscriber {
            delay: Duration::from_millis(5),
            fail: false,
        });
        let report = benchmark_transcriber(
            "fake",
            transcriber,
            b"audio",
            "audio/wav",
            &TranscribePolicy::default(),
            4,
            2,
        )
        .await;
        assert_eq!(report.requests, 4);
        assert_eq!(report.succeeded, 4);
        assert_eq!(report.samples.len(), 4);
        assert!(report.mean_ms >= 4.0);
        assert!(report.elapsed_ms >= 9, "four 5ms calls at concurrency 2");

        let failing: Arc<dyn Transcriber> = Arc::new(FixedTranscriber {
            delay: Duration::from_millis(1),
            fail: true,
        });
        let report = benchmark_transcriber(
            "failing",
            failing,
            b"audio",
            "audio/wav",
            &TranscribePolicy::default(),
            2,
            1,
        )
        .await;
        assert_eq!(report.succeeded, 0);
        assert_eq!(report.samples[0].error.as_deref(), Some("fake failure"));
    }
}
