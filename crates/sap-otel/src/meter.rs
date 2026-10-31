//! Usage metric instruments bound to the global meter provider.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram};
use sap_core::usage::UsageContext;

/// Meter scope name for the usage instruments.
const METER_SCOPE: &str = "sap";

/// Metric handle registry for usage recording.
///
/// Cheap to clone. Built from the global meter provider, so it is safe to
/// construct before or without calling [`crate::init`] — in that case every
/// instrument is a no-op and every `record_*` call is harmless.
#[derive(Clone)]
pub struct UsageMeter {
    llm_input_tokens: Counter<u64>,
    llm_input_cached_tokens: Counter<u64>,
    llm_output_tokens: Counter<u64>,
    model_calls: Counter<u64>,
    audio_seconds_counter: Counter<f64>,
    audio_bytes_counter: Counter<u64>,
    escalations: Counter<u64>,
    failures: Counter<u64>,
    turns: Counter<u64>,
    usage_write_failures: Counter<u64>,
    llm_inference_duration: Histogram<f64>,
    model_duration: Histogram<f64>,
    pipeline_duration: Histogram<f64>,
    stage_duration: Histogram<f64>,
    queue_wait: Histogram<f64>,
    audio_seconds_histogram: Histogram<f64>,
    audio_bytes_histogram: Histogram<u64>,
    active_runs: Arc<AtomicU64>,
}

impl UsageMeter {
    /// Builds every instrument from the global meter provider.
    #[must_use]
    pub fn new() -> Self {
        let meter = opentelemetry::global::meter(METER_SCOPE);

        let active_runs = Arc::new(AtomicU64::new(0));
        let gauge_active_runs = Arc::clone(&active_runs);
        // The callback stays registered with the meter; the returned handle is
        // intentionally discarded (it holds no state of its own).
        meter
            .u64_observable_gauge("sap.pipeline.active_runs")
            .with_description("In-flight pipeline runs (concurrency).")
            .with_callback(move |observer| {
                observer.observe(gauge_active_runs.load(Ordering::Relaxed), &[]);
            })
            .build();

        Self {
            llm_input_tokens: meter
                .u64_counter("sap.llm.input_tokens")
                .with_description("Raw LLM input (prompt) tokens.")
                .build(),
            llm_input_cached_tokens: meter
                .u64_counter("sap.llm.input_cached_tokens")
                .with_description("Cached LLM input tokens.")
                .build(),
            llm_output_tokens: meter
                .u64_counter("sap.llm.output_tokens")
                .with_description("LLM completion tokens.")
                .build(),
            model_calls: meter
                .u64_counter("sap.model.calls")
                .with_description("Hosted model call count.")
                .build(),
            audio_seconds_counter: meter
                .f64_counter("sap.audio.seconds")
                .with_description("Audio seconds processed/generated.")
                .with_unit("s")
                .build(),
            audio_bytes_counter: meter
                .u64_counter("sap.audio.bytes")
                .with_description("Audio bytes processed/generated.")
                .with_unit("By")
                .build(),
            escalations: meter
                .u64_counter("sap.pipeline.escalations")
                .with_description("Escalation events triggered.")
                .build(),
            failures: meter
                .u64_counter("sap.pipeline.failures")
                .with_description("Failed pipeline runs.")
                .build(),
            turns: meter
                .u64_counter("sap.live.turns")
                .with_description("Conversational turns handled.")
                .build(),
            usage_write_failures: meter
                .u64_counter("sap.pipeline.usage_write_failures")
                .with_description("Usage-record write failures.")
                .build(),
            llm_inference_duration: meter
                .f64_histogram("sap.llm.inference.duration_seconds")
                .with_description("Per LLM call wall-clock time.")
                .with_unit("s")
                .build(),
            model_duration: meter
                .f64_histogram("sap.model.duration_seconds")
                .with_description("Per model call wall-clock time.")
                .with_unit("s")
                .build(),
            pipeline_duration: meter
                .f64_histogram("sap.pipeline.duration_seconds")
                .with_description("Total run duration.")
                .with_unit("s")
                .build(),
            stage_duration: meter
                .f64_histogram("sap.pipeline.stage.duration_seconds")
                .with_description("Per-stage duration.")
                .with_unit("s")
                .build(),
            queue_wait: meter
                .f64_histogram("sap.pipeline.queue_wait_seconds")
                .with_description("Enqueue-to-dequeue wait time.")
                .with_unit("s")
                .build(),
            audio_seconds_histogram: meter
                .f64_histogram("sap.audio.seconds")
                .with_description("Audio seconds distribution.")
                .with_unit("s")
                .build(),
            audio_bytes_histogram: meter
                .u64_histogram("sap.audio.bytes")
                .with_description("Audio bytes distribution.")
                .with_unit("By")
                .build(),
            active_runs,
        }
    }

    /// Records LLM token usage and inference duration for one model call.
    pub fn record_llm(
        &self,
        run_id: &str,
        ctx: &UsageContext,
        input: u64,
        input_cached: u64,
        output: u64,
        duration: Duration,
    ) {
        let attrs = base_attrs(run_id, ctx);
        self.llm_input_tokens.add(input, &attrs);
        self.llm_input_cached_tokens.add(input_cached, &attrs);
        self.llm_output_tokens.add(output, &attrs);
        self.llm_inference_duration
            .record(duration.as_secs_f64(), &attrs);
    }

    /// Records one hosted (STT/TTS/diarization) model call.
    #[allow(clippy::too_many_arguments)]
    pub fn record_model(
        &self,
        run_id: &str,
        ctx: &UsageContext,
        model: &str,
        version: &str,
        audio_seconds: f64,
        audio_bytes: u64,
        duration: Duration,
    ) {
        let mut attrs = base_attrs(run_id, ctx);
        attrs.push(KeyValue::new("model.name", model.to_string()));
        attrs.push(KeyValue::new("model.version", version.to_string()));

        self.model_calls.add(1, &attrs);
        self.audio_seconds_counter.add(audio_seconds, &attrs);
        self.audio_bytes_counter.add(audio_bytes, &attrs);
        self.model_duration.record(duration.as_secs_f64(), &attrs);
        self.audio_seconds_histogram.record(audio_seconds, &attrs);
        self.audio_bytes_histogram.record(audio_bytes, &attrs);
    }

    /// Records one pipeline stage duration.
    pub fn record_stage(&self, run_id: &str, ctx: &UsageContext, stage: &str, duration: Duration) {
        let mut attrs = base_attrs(run_id, ctx);
        attrs.push(KeyValue::new("stage.name", stage.to_string()));
        self.stage_duration.record(duration.as_secs_f64(), &attrs);
    }

    /// Records the total pipeline run duration.
    pub fn record_pipeline_duration(&self, run_id: &str, ctx: &UsageContext, duration: Duration) {
        self.pipeline_duration
            .record(duration.as_secs_f64(), &base_attrs(run_id, ctx));
    }

    /// Records the queue-wait duration for a run.
    pub fn record_queue_wait(&self, run_id: &str, ctx: &UsageContext, duration: Duration) {
        self.queue_wait
            .record(duration.as_secs_f64(), &base_attrs(run_id, ctx));
    }

    /// Records the number of escalation events for a run.
    pub fn record_escalations(&self, run_id: &str, ctx: &UsageContext, count: u64) {
        self.escalations.add(count, &base_attrs(run_id, ctx));
    }

    /// Records a failed run.
    pub fn record_failure(&self, run_id: &str, ctx: &UsageContext) {
        self.failures.add(1, &base_attrs(run_id, ctx));
    }

    /// Records a conversational turn.
    pub fn record_turn(&self, run_id: &str, ctx: &UsageContext) {
        self.turns.add(1, &base_attrs(run_id, ctx));
    }

    /// Records a failed usage-record write.
    pub fn record_usage_write_failure(&self, run_id: &str, ctx: &UsageContext) {
        self.usage_write_failures.add(1, &base_attrs(run_id, ctx));
    }

    /// Sets the current number of in-flight runs (synchronous gauge).
    pub fn set_active_runs(&self, value: u64) {
        self.active_runs.store(value, Ordering::Relaxed);
    }
}

impl Default for UsageMeter {
    fn default() -> Self {
        Self::new()
    }
}

/// Builds the shared attribute set injected on every recording: `run.id` and,
/// when present, `external.id`.
fn base_attrs(run_id: &str, ctx: &UsageContext) -> Vec<KeyValue> {
    let mut attrs = vec![KeyValue::new("run.id", run_id.to_string())];
    if let Some(external_id) = ctx.external_id.as_deref().filter(|e| !e.is_empty()) {
        attrs.push(KeyValue::new("external.id", external_id.to_string()));
    }
    attrs
}
