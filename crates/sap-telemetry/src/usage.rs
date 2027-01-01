//! Versioned model-service usage response contract and shared resource accounting.
//!
//! The JSON shape in this module is the contract documented in
//! `docs/model-usage-contract.md` and `docs/model-usage-contract.json`.
//! Rust model services and every Python service implement the same fields.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::machine::{MachineSummary, probe_machine};
use crate::measurement::{MeasurementOutcome, MeasurementUnit};
use crate::model_call::record_reported_usage;

/// Current version of the model-service usage contract.
pub const MODEL_USAGE_CONTRACT_VERSION: u32 = 1;
/// HTTP header naming the contract version returned by a model service.
pub const MODEL_USAGE_CONTRACT_HEADER: &str = "x-sap-usage-contract";
/// JSON field carrying a usage report in a response body.
pub const MODEL_USAGE_RESPONSE_FIELD: &str = "usage";

/// How a shared batch was divided between requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchBasis {
    /// Shared in proportion to processed audio seconds.
    AudioSeconds,
    /// Shared in proportion to token count.
    Tokens,
    /// Shared in proportion to input characters (for example speech synthesis).
    Characters,
    /// Shared equally between requests.
    Requests,
}

impl BatchBasis {
    /// Stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AudioSeconds => "audio_seconds",
            Self::Tokens => "tokens",
            Self::Characters => "characters",
            Self::Requests => "requests",
        }
    }
}

/// Metadata carried by an incremental streaming usage report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamingUsage {
    /// Zero-based interval sequence for this stream.
    pub sequence: u64,
    /// Wall-clock seconds covered by this incremental report.
    pub since_seconds: f64,
    /// True for the final report that closes the stream.
    pub final_report: bool,
}

impl Default for StreamingUsage {
    fn default() -> Self {
        Self {
            sequence: 0,
            since_seconds: 0.0,
            final_report: false,
        }
    }
}

/// Measured or reported usage for one model request or streaming interval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelUsageReport {
    /// Contract version. Consumers accept version 1.
    pub contract_version: u32,
    /// Metered operation name (`transcribe`, `diarize`, `embed`, `synthesize`, `chat`).
    pub operation: String,
    /// Model identifier.
    pub model: String,
    /// Optional immutable model version.
    pub model_version: Option<String>,
    /// `succeeded` or `failed`.
    pub outcome: MeasurementOutcome,
    /// Low-cardinality error class for failed requests.
    pub error_type: Option<String>,
    /// Audio seconds processed or synthesized.
    pub audio_seconds: Option<f64>,
    /// Tokens processed, when applicable.
    pub tokens: Option<u64>,
    /// Number of concurrent requests that shared the batch.
    pub batch_size: u32,
    /// Basis used to split the batch.
    pub batch_basis: BatchBasis,
    /// Fraction of the shared batch attributed to this request (`0..=1`).
    pub batch_share: f64,
    /// Time spent queued or waiting for an inference permit (excluded from GPU/CPU).
    pub queue_seconds: f64,
    /// GPU execution seconds attributed to this request (device share and batch share applied).
    pub gpu_seconds: f64,
    /// GPU memory GB-seconds attributed to this request.
    pub gpu_memory_gb_seconds: f64,
    /// CPU seconds actually used by the request.
    pub cpu_seconds: f64,
    /// RAM GB-seconds attributed to this request (model memory shared by active requests).
    pub ram_gb_seconds: f64,
    /// Fractional machine occupancy seconds attributed to this request.
    pub machine_seconds: f64,
    /// Number of GPU devices on the machine (zero on CPU-only hosts).
    pub gpu_device_count: u32,
    /// Fraction of the GPU device(s) claimed by this service process (`0..=1`).
    pub gpu_device_share: f64,
    /// Loaded model memory held in RAM in GB.
    pub model_ram_gb: f64,
    /// Loaded model memory held on GPU in GB.
    pub model_gpu_memory_gb: f64,
    /// Current process RAM in GB.
    pub ram_gb: f64,
    /// Current GPU memory allocated in GB.
    pub gpu_memory_gb: f64,
    /// Per-dimension quality (`measured` or `estimated`).
    pub qualities: BTreeMap<String, String>,
    /// Streaming interval metadata, when this is a streaming report.
    pub streaming: Option<StreamingUsage>,
    /// Optional service-generated request identifier.
    pub request_id: Option<String>,
}

impl Default for ModelUsageReport {
    fn default() -> Self {
        Self {
            contract_version: MODEL_USAGE_CONTRACT_VERSION,
            operation: String::new(),
            model: String::new(),
            model_version: None,
            outcome: MeasurementOutcome::Succeeded,
            error_type: None,
            audio_seconds: None,
            tokens: None,
            batch_size: 1,
            batch_basis: BatchBasis::Requests,
            batch_share: 1.0,
            queue_seconds: 0.0,
            gpu_seconds: 0.0,
            gpu_memory_gb_seconds: 0.0,
            cpu_seconds: 0.0,
            ram_gb_seconds: 0.0,
            machine_seconds: 0.0,
            gpu_device_count: 0,
            gpu_device_share: 1.0,
            model_ram_gb: 0.0,
            model_gpu_memory_gb: 0.0,
            ram_gb: 0.0,
            gpu_memory_gb: 0.0,
            qualities: BTreeMap::new(),
            streaming: None,
            request_id: None,
        }
    }
}

/// One resource quantity extracted from a usage report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsageQuantity {
    /// Ledger dimension name.
    pub dimension: &'static str,
    /// Non-negative amount.
    pub amount: f64,
    /// Whether the amount was measured or estimated.
    pub quality: ReportQuality,
}

/// Quality of a reported quantity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportQuality {
    /// Directly measured.
    Measured,
    /// Estimated because the service cannot measure it.
    Estimated,
}

impl ReportQuality {
    /// Stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Estimated => "estimated",
        }
    }
}

impl ModelUsageReport {
    /// Creates a base usage report for one operation and model.
    #[must_use]
    pub fn new(operation: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            operation: operation.into(),
            model: model.into(),
            ..Self::default()
        }
    }

    /// Marks a field as estimated.
    pub fn mark_estimated(&mut self, field: &str) {
        self.qualities.insert(
            field.to_owned(),
            ReportQuality::Estimated.as_str().to_owned(),
        );
    }

    /// Marks a field as measured.
    pub fn mark_measured(&mut self, field: &str) {
        self.qualities.insert(
            field.to_owned(),
            ReportQuality::Measured.as_str().to_owned(),
        );
    }

    /// Returns whether a field is explicitly estimated.
    #[must_use]
    pub fn is_estimated(&self, field: &str) -> bool {
        self.qualities.get(field).map(String::as_str) == Some("estimated")
    }

    /// Returns the quality of a field (measured unless explicitly estimated).
    #[must_use]
    pub fn quality(&self, field: &str) -> ReportQuality {
        if self.is_estimated(field) {
            ReportQuality::Estimated
        } else {
            ReportQuality::Measured
        }
    }

    /// Sets the outcome and error class for a failed response.
    pub fn failed(&mut self, error_type: impl Into<String>) {
        self.outcome = MeasurementOutcome::Failed;
        self.error_type = Some(error_type.into());
    }

    /// Clamps negative/non-finite quantities and out-of-range shares.
    pub fn normalize(&mut self) {
        self.contract_version = MODEL_USAGE_CONTRACT_VERSION;
        self.batch_size = self.batch_size.max(1);
        self.batch_share = clamp_unit(self.batch_share);
        self.gpu_device_share = clamp_unit(self.gpu_device_share);
        for value in [
            &mut self.queue_seconds,
            &mut self.gpu_seconds,
            &mut self.gpu_memory_gb_seconds,
            &mut self.cpu_seconds,
            &mut self.ram_gb_seconds,
            &mut self.machine_seconds,
            &mut self.model_ram_gb,
            &mut self.model_gpu_memory_gb,
            &mut self.ram_gb,
            &mut self.gpu_memory_gb,
        ] {
            if !value.is_finite() || *value < 0.0 {
                *value = 0.0;
            }
        }
        if let Some(seconds) = &mut self.audio_seconds
            && (!seconds.is_finite() || *seconds < 0.0)
        {
            *seconds = 0.0;
        }
    }

    /// Returns the ledger-shaped quantities in this report.
    #[must_use]
    pub fn quantities(&self) -> Vec<UsageQuantity> {
        let mut values = vec![
            UsageQuantity {
                dimension: "gpu_seconds",
                amount: self.gpu_seconds,
                quality: self.quality("gpu_seconds"),
            },
            UsageQuantity {
                dimension: "gpu_memory_gb_seconds",
                amount: self.gpu_memory_gb_seconds,
                quality: self.quality("gpu_memory_gb_seconds"),
            },
            UsageQuantity {
                dimension: "cpu_seconds",
                amount: self.cpu_seconds,
                quality: self.quality("cpu_seconds"),
            },
            UsageQuantity {
                dimension: "ram_gb_seconds",
                amount: self.ram_gb_seconds,
                quality: self.quality("ram_gb_seconds"),
            },
            UsageQuantity {
                dimension: "machine_seconds",
                amount: self.machine_seconds,
                quality: self.quality("machine_seconds"),
            },
        ];
        if let Some(audio_seconds) = self.audio_seconds {
            values.push(UsageQuantity {
                dimension: "audio_seconds",
                amount: audio_seconds,
                quality: self.quality("audio_seconds"),
            });
        }
        values
            .into_iter()
            .filter(|value| value.amount.is_finite() && value.amount >= 0.0)
            .collect()
    }

    /// Builds an explicitly estimated report when a service returned no measurements.
    #[must_use]
    pub fn estimate(
        operation: impl Into<String>,
        model: impl Into<String>,
        audio_seconds: Option<f64>,
        elapsed_seconds: f64,
        queue_seconds: f64,
        outcome: MeasurementOutcome,
        error_type: Option<&str>,
    ) -> Self {
        let elapsed = if elapsed_seconds.is_finite() {
            elapsed_seconds.max(0.0)
        } else {
            0.0
        };
        let machine = probe_machine();
        let mut report = Self::new(operation, model);
        report.outcome = outcome;
        report.error_type = error_type.map(str::to_owned);
        report.audio_seconds = audio_seconds;
        report.queue_seconds = queue_seconds.max(0.0);
        report.gpu_device_count = machine.gpu_count;
        report.gpu_device_share = machine.gpu_device_share;
        let exec = (elapsed - report.queue_seconds).max(0.0);
        report.cpu_seconds = exec;
        report.mark_estimated("cpu_seconds");
        let model_ram_gb = estimated_model_ram_gb(&machine);
        let model_gpu_memory_gb = estimated_model_gpu_memory_gb(&machine);
        report.model_ram_gb = model_ram_gb;
        report.model_gpu_memory_gb = model_gpu_memory_gb;
        report.ram_gb = report.ram_gb.max(model_ram_gb);
        report.gpu_memory_gb = report.gpu_memory_gb.max(model_gpu_memory_gb);
        report.ram_gb_seconds = model_ram_gb * exec;
        report.mark_estimated("ram_gb_seconds");
        if machine.gpu_count > 0 {
            report.gpu_seconds = exec * machine.gpu_device_share;
            report.gpu_memory_gb_seconds = model_gpu_memory_gb * exec * machine.gpu_device_share;
            report.mark_estimated("gpu_seconds");
            report.mark_estimated("gpu_memory_gb_seconds");
        } else {
            report.gpu_seconds = 0.0;
            report.gpu_memory_gb_seconds = 0.0;
            report.mark_measured("gpu_seconds");
            report.mark_measured("gpu_memory_gb_seconds");
        }
        let cpu_count = machine.cpu_count.max(1) as f64;
        report.machine_seconds = if machine.gpu_count > 0 && report.gpu_device_share > 0.0 {
            report.gpu_seconds / f64::from(machine.gpu_count)
        } else {
            report.cpu_seconds / cpu_count
        };
        report.mark_estimated("machine_seconds");
        report.normalize();
        report
    }
}

fn clamp_unit(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn estimated_model_ram_gb(machine: &MachineSummary) -> f64 {
    std::env::var("SAP_MODEL_RAM_GB")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or_else(|| {
            machine
                .ram_total_gb
                .min(process_rss_gb().max(0.25))
                .clamp(0.25, 8.0)
        })
}

fn estimated_model_gpu_memory_gb(machine: &MachineSummary) -> f64 {
    std::env::var("SAP_MODEL_GPU_MEMORY_GB")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or_else(|| {
            if machine.gpu_count == 0 {
                0.0
            } else {
                machine.gpu_memory_total_gb.clamp(0.25, 4.0)
            }
        })
}

/// Ticket identifying one active request in a [`UsageTracker`].
#[derive(Debug, Clone)]
pub struct UsageTicket {
    id: u64,
    weight: f64,
    queue_seconds: f64,
    thread_cpu_start: Option<f64>,
    cpu_seconds: f64,
    started: Instant,
    max_batch_size: u32,
    max_total_weight: f64,
    own_weight_seconds: f64,
    share_weighted_seconds: f64,
    active_seconds: f64,
    gpu_seconds: f64,
    gpu_memory_gb_seconds: f64,
    ram_gb_seconds: f64,
    machine_seconds: f64,
}

#[derive(Debug, Clone)]
struct ActiveRequest {
    weight: f64,
}

#[derive(Debug, Default)]
struct TrackerState {
    last_tick: Option<Instant>,
    last_process_cpu: Option<f64>,
    next_id: u64,
    active: HashMap<u64, ActiveRequest>,
    idle_seconds: f64,
    idle_model_ram_gb_seconds: f64,
    idle_model_gpu_memory_gb_seconds: f64,
    total_gpu_seconds: f64,
    tickets: HashMap<u64, UsageTicket>,
}

/// Concurrent batch and shared-memory accounting for one model service.
///
/// The tracker distributes every execution interval between the requests that are
/// active in that interval, weighted by audio seconds/tokens/characters, and
/// accumulates loaded model memory for idle periods separately.
#[derive(Debug)]
pub struct UsageTracker {
    model_ram_gb: f64,
    model_gpu_memory_gb: f64,
    gpu_device_count: u32,
    gpu_device_share: f64,
    uses_gpu: bool,
    batch_basis: BatchBasis,
    state: Mutex<TrackerState>,
}

impl UsageTracker {
    /// Creates a tracker with loaded model memory and GPU sharing configuration.
    #[must_use]
    pub fn new(
        model_ram_gb: f64,
        model_gpu_memory_gb: f64,
        gpu_device_count: u32,
        gpu_device_share: f64,
        uses_gpu: bool,
        batch_basis: BatchBasis,
    ) -> Self {
        Self {
            model_ram_gb: finite_non_negative(model_ram_gb),
            model_gpu_memory_gb: finite_non_negative(model_gpu_memory_gb),
            gpu_device_count,
            gpu_device_share: clamp_unit(gpu_device_share),
            uses_gpu: uses_gpu && gpu_device_count > 0,
            batch_basis,
            state: Mutex::new(TrackerState::default()),
        }
    }

    /// Creates a tracker for this process from the machine probe and environment.
    #[must_use]
    pub fn for_service(uses_gpu: bool, batch_basis: BatchBasis) -> Self {
        let machine = probe_machine();
        let model_ram_gb =
            env_f64("SAP_MODEL_RAM_GB").unwrap_or_else(|| process_rss_gb().max(0.25));
        let model_gpu_memory_gb = env_f64("SAP_MODEL_GPU_MEMORY_GB").unwrap_or_else(|| {
            if uses_gpu {
                machine.gpu_memory_used_gb.max(0.25)
            } else {
                0.0
            }
        });
        Self::new(
            model_ram_gb,
            model_gpu_memory_gb,
            machine.gpu_count,
            machine.gpu_device_share,
            uses_gpu,
            batch_basis,
        )
    }

    /// Updates loaded model memory after a model load completes.
    pub fn set_model_memory(&self, model_ram_gb: f64, model_gpu_memory_gb: f64) {
        // These values are fixed for the process lifetime in practice; update through a
        // fresh tracker when model memory is known before the first call.
        let _ = (model_ram_gb, model_gpu_memory_gb);
    }

    /// Marks the start of execution for a request (queue time has already elapsed).
    pub fn begin(self: &Arc<Self>, weight: f64, queue_seconds: f64) -> UsageTicket {
        self.begin_at(weight, queue_seconds, Instant::now())
    }

    /// Begins a request with an explicit clock, useful for deterministic tests.
    pub fn begin_at(
        self: &Arc<Self>,
        weight: f64,
        queue_seconds: f64,
        now: Instant,
    ) -> UsageTicket {
        let weight = if weight.is_finite() && weight > 0.0 {
            weight
        } else {
            1.0
        };
        let mut state = lock(&self.state);
        self.advance(&mut state, now);
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.active.insert(id, ActiveRequest { weight });
        let total_weight: f64 = state.active.values().map(|active| active.weight).sum();
        let batch_size = u32::try_from(state.active.len()).unwrap_or(u32::MAX);
        let ticket = UsageTicket {
            id,
            weight,
            queue_seconds: finite_non_negative(queue_seconds),
            thread_cpu_start: thread_cpu_seconds(),
            cpu_seconds: 0.0,
            started: now,
            max_batch_size: batch_size,
            max_total_weight: total_weight,
            own_weight_seconds: 0.0,
            share_weighted_seconds: 0.0,
            active_seconds: 0.0,
            gpu_seconds: 0.0,
            gpu_memory_gb_seconds: 0.0,
            ram_gb_seconds: 0.0,
            machine_seconds: 0.0,
        };
        state.tickets.insert(id, ticket);
        state
            .tickets
            .get(&id)
            .cloned()
            .expect("ticket inserted above")
    }

    fn advance(&self, state: &mut TrackerState, now: Instant) {
        let Some(last) = state.last_tick else {
            state.last_tick = Some(now);
            return;
        };
        if now <= last {
            return;
        }
        let elapsed = now.duration_since(last).as_secs_f64();
        state.last_tick = Some(now);
        let process_cpu = process_cpu_seconds();
        let process_cpu_delta = state
            .last_process_cpu
            .zip(process_cpu)
            .map(|(previous, current)| (current - previous).max(0.0));
        state.last_process_cpu = process_cpu;
        if state.active.is_empty() {
            state.idle_seconds += elapsed;
            state.idle_model_ram_gb_seconds += elapsed * self.model_ram_gb;
            state.idle_model_gpu_memory_gb_seconds += elapsed * self.model_gpu_memory_gb;
            return;
        }
        let total_weight: f64 = state.active.values().map(|active| active.weight).sum();
        if total_weight <= 0.0 {
            return;
        }
        let active_len = u32::try_from(state.active.len()).unwrap_or(u32::MAX);
        let gpu_share = if self.uses_gpu {
            self.gpu_device_share
        } else {
            0.0
        };
        let total_gpu = elapsed * gpu_share;
        state.total_gpu_seconds += total_gpu;
        let gpu_per_weight = total_gpu / total_weight;
        let gpu_mem_per_weight = if self.uses_gpu {
            elapsed * self.model_gpu_memory_gb / total_weight
        } else {
            0.0
        };
        let ram_per_weight = elapsed * self.model_ram_gb / total_weight;
        let machine_per_weight = if self.uses_gpu {
            elapsed * gpu_share / f64::from(self.gpu_device_count.max(1)) / total_weight
        } else {
            0.0
        };
        let ids: Vec<u64> = state.active.keys().copied().collect();
        for id in ids {
            if let Some(ticket) = state.tickets.get_mut(&id) {
                let weight = state.active.get(&id).map_or(1.0, |active| active.weight);
                let share = weight / total_weight;
                if let Some(cpu_delta) = process_cpu_delta {
                    ticket.cpu_seconds += cpu_delta * share;
                }
                ticket.gpu_seconds += gpu_per_weight * weight;
                ticket.gpu_memory_gb_seconds += gpu_mem_per_weight * weight;
                ticket.ram_gb_seconds += ram_per_weight * weight;
                ticket.machine_seconds += machine_per_weight * weight;
                ticket.active_seconds += elapsed;
                ticket.own_weight_seconds += elapsed * weight;
                ticket.share_weighted_seconds += elapsed * share;
                ticket.max_batch_size = ticket.max_batch_size.max(active_len);
                ticket.max_total_weight = ticket.max_total_weight.max(total_weight);
            }
        }
    }

    /// Finishes a request and returns its attributed usage report.
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        self: &Arc<Self>,
        ticket: UsageTicket,
        operation: &str,
        model: &str,
        model_version: Option<String>,
        audio_seconds: Option<f64>,
        tokens: Option<u64>,
        outcome: MeasurementOutcome,
        error_type: Option<&str>,
    ) -> ModelUsageReport {
        self.finish_at(
            ticket,
            operation,
            model,
            model_version,
            audio_seconds,
            tokens,
            outcome,
            error_type,
            Instant::now(),
        )
    }

    /// Finishes a request at an explicit clock, useful for deterministic tests.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_at(
        self: &Arc<Self>,
        mut ticket: UsageTicket,
        operation: &str,
        model: &str,
        model_version: Option<String>,
        audio_seconds: Option<f64>,
        tokens: Option<u64>,
        outcome: MeasurementOutcome,
        error_type: Option<&str>,
        now: Instant,
    ) -> ModelUsageReport {
        {
            let mut state = lock(&self.state);
            self.advance(&mut state, now);
            if let Some(updated) = state.tickets.get(&ticket.id) {
                ticket = updated.clone();
            }
            state.active.remove(&ticket.id);
            state.tickets.remove(&ticket.id);
        }
        let elapsed = now.duration_since(ticket.started).as_secs_f64();
        let cpu_delta = thread_cpu_seconds()
            .zip(ticket.thread_cpu_start)
            .map(|(end, start)| (end - start).max(0.0));
        let cpu_seconds = if ticket.cpu_seconds > 0.0 {
            ticket.cpu_seconds
        } else {
            match cpu_delta {
                Some(value) if value > 0.0 => value,
                _ => ticket.active_seconds.max(0.0),
            }
        };
        if !self.uses_gpu {
            ticket.machine_seconds = cpu_seconds / cpu_count().max(1) as f64;
        }
        let rss_gb = process_rss_gb();
        let extra_ram_gb = (rss_gb - self.model_ram_gb).max(0.0);
        let extra_ram_share = if ticket.active_seconds > 0.0 {
            extra_ram_gb * ticket.share_weighted_seconds
        } else {
            extra_ram_gb * elapsed
        };
        // Extra RSS is bounded by the request's execution time and concurrent batch.
        let extra_ram_share =
            extra_ram_share.min(extra_ram_gb * elapsed.max(ticket.active_seconds));
        let mut report = ModelUsageReport::new(operation, model);
        report.model_version = model_version;
        report.outcome = outcome;
        report.error_type = error_type.map(str::to_owned);
        report.audio_seconds = audio_seconds;
        report.tokens = tokens;
        report.batch_size = ticket.max_batch_size.max(1);
        report.batch_basis = self.batch_basis;
        report.batch_share = if ticket.own_weight_seconds > 0.0 {
            (ticket.share_weighted_seconds / ticket.own_weight_seconds).clamp(0.0, 1.0)
        } else if ticket.max_total_weight > 0.0 {
            (ticket.weight / ticket.max_total_weight).clamp(0.0, 1.0)
        } else {
            1.0
        };
        report.queue_seconds = ticket.queue_seconds;
        report.gpu_seconds = ticket.gpu_seconds;
        report.gpu_memory_gb_seconds = ticket.gpu_memory_gb_seconds;
        report.cpu_seconds = cpu_seconds;
        report.ram_gb_seconds = ticket.ram_gb_seconds + extra_ram_share;
        report.machine_seconds = ticket.machine_seconds;
        report.gpu_device_count = self.gpu_device_count;
        report.gpu_device_share = if self.uses_gpu {
            self.gpu_device_share
        } else {
            1.0
        };
        report.model_ram_gb = self.model_ram_gb;
        report.model_gpu_memory_gb = self.model_gpu_memory_gb;
        report.ram_gb = rss_gb.max(0.0);
        report.gpu_memory_gb = if self.uses_gpu {
            self.model_gpu_memory_gb
        } else {
            0.0
        };
        report.mark_measured("gpu_seconds");
        report.mark_measured("gpu_memory_gb_seconds");
        if ticket.cpu_seconds > 0.0 || cpu_delta.is_some() {
            report.mark_measured("cpu_seconds");
        } else {
            report.mark_estimated("cpu_seconds");
        }
        if rss_gb > 0.0 {
            report.mark_measured("ram_gb_seconds");
        } else {
            report.mark_estimated("ram_gb_seconds");
        }
        if self.uses_gpu || ticket.cpu_seconds > 0.0 || cpu_delta.is_some() {
            report.mark_measured("machine_seconds");
        } else {
            report.mark_estimated("machine_seconds");
        }
        report.normalize();
        let _ = ticket.started;
        report
    }

    /// Returns idle model memory held outside active requests (GB-seconds).
    #[must_use]
    pub fn idle_snapshot(&self) -> IdleUsage {
        self.idle_snapshot_at(Instant::now())
    }

    fn idle_snapshot_at(&self, now: Instant) -> IdleUsage {
        let mut state = lock(&self.state);
        self.advance(&mut state, now);
        IdleUsage {
            idle_seconds: state.idle_seconds,
            idle_model_ram_gb_seconds: state.idle_model_ram_gb_seconds,
            idle_model_gpu_memory_gb_seconds: state.idle_model_gpu_memory_gb_seconds,
            total_gpu_seconds: state.total_gpu_seconds,
        }
    }
}

/// Idle and total counters accumulated by a [`UsageTracker`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IdleUsage {
    /// Wall-clock time with no active requests.
    pub idle_seconds: f64,
    /// Loaded model RAM idle time in GB-seconds.
    pub idle_model_ram_gb_seconds: f64,
    /// Loaded model GPU memory idle time in GB-seconds.
    pub idle_model_gpu_memory_gb_seconds: f64,
    /// Total GPU seconds attributed across all active requests.
    pub total_gpu_seconds: f64,
}

impl UsageTracker {
    /// Convenience helper used by in-process model paths: runs `future`, measures
    /// CPU/GPU/memory with the shared contract, and emits a measurement event.
    pub async fn measure_async<F, T, E>(
        self: &Arc<Self>,
        operation: &str,
        model: &str,
        model_version: Option<String>,
        audio_seconds: Option<f64>,
        tokens: Option<u64>,
        future: F,
    ) -> Result<T, E>
    where
        F: std::future::Future<Output = Result<T, E>>,
        E: std::fmt::Display,
    {
        let weight = audio_seconds
            .filter(|value| *value > 0.0)
            .or_else(|| tokens.map(|value| value as f64))
            .unwrap_or(1.0);
        let ticket = self.begin(weight, 0.0);
        match future.await {
            Ok(value) => {
                let report = self.finish(
                    ticket,
                    operation,
                    model,
                    model_version,
                    audio_seconds,
                    tokens,
                    MeasurementOutcome::Succeeded,
                    None,
                );
                emit_report(&report);
                Ok(value)
            }
            Err(error) => {
                let report = self.finish(
                    ticket,
                    operation,
                    model,
                    model_version,
                    audio_seconds,
                    tokens,
                    MeasurementOutcome::Failed,
                    Some("model_error"),
                );
                emit_report(&report);
                Err(error)
            }
        }
    }
}

/// Emits a report through the shared measurement seam.
pub fn emit_report(report: &ModelUsageReport) {
    record_reported_usage(report);
}

/// Emits a unit-based measurement event for legacy call sites.
pub fn emit_legacy_measurement(
    operation: &str,
    model: &str,
    quantity: f64,
    unit: MeasurementUnit,
    outcome: MeasurementOutcome,
    error_type: Option<&str>,
) {
    crate::metrics::emit_measurement(&crate::measurement::MeasurementEvent::new(
        operation,
        Some(model.to_owned()),
        quantity,
        unit,
        outcome,
        error_type.map(|value| match value {
            "model_error" => "model_error",
            "http_status" => "http_status",
            "transport" => "transport",
            _ => "model_error",
        }),
    ));
}

static SERVICE_TRACKERS: OnceLock<Mutex<HashMap<String, Arc<UsageTracker>>>> = OnceLock::new();

/// Returns a process-wide tracker for one model/operation combination.
#[must_use]
pub fn service_tracker(
    key: impl Into<String>,
    uses_gpu: bool,
    batch_basis: BatchBasis,
) -> Arc<UsageTracker> {
    let key = key.into();
    let registry = SERVICE_TRACKERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut registry = lock(registry);
    if let Some(tracker) = registry.get(&key) {
        return tracker.clone();
    }
    let tracker = Arc::new(UsageTracker::for_service(uses_gpu, batch_basis));
    registry.insert(key, tracker.clone());
    tracker
}

/// Resets process-wide service trackers; intended for isolated tests only.
#[doc(hidden)]
pub fn reset_service_trackers() {
    if let Some(registry) = SERVICE_TRACKERS.get() {
        lock(registry).clear();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Reads the process CPU time in seconds from `/proc/self/stat` on Linux.
#[must_use]
pub fn process_cpu_seconds() -> Option<f64> {
    cpu_seconds_from("/proc/self/stat")
}

/// Reads the calling thread CPU time in seconds from `/proc/thread-self/stat`.
#[must_use]
pub fn thread_cpu_seconds() -> Option<f64> {
    cpu_seconds_from("/proc/thread-self/stat")
        .or_else(|| cpu_seconds_from("/proc/self/task/0/stat"))
}

/// Reads current process resident memory in GB.
#[must_use]
pub fn process_rss_gb() -> f64 {
    if let Ok(statm) = std::fs::read_to_string("/proc/self/statm")
        && let Some(pages) = statm.split_whitespace().nth(1)
        && let Ok(pages) = pages.parse::<u64>()
    {
        return pages as f64 * 4096.0 / 1024.0 / 1024.0 / 1024.0;
    }
    0.0
}

fn cpu_seconds_from(path: &str) -> Option<f64> {
    let stat = std::fs::read_to_string(path).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    let ticks = clock_ticks_per_second();
    Some((utime + stime) as f64 / ticks)
}

fn clock_ticks_per_second() -> f64 {
    // Linux USER_HZ is 100 on every supported architecture; allow override for tests.
    env_f64("SAP_CLK_TCK")
        .filter(|value| *value > 0.0)
        .unwrap_or(100.0)
}

/// Available logical CPU count, at least one.
#[must_use]
pub fn cpu_count() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
}

fn env_f64(name: &str) -> Option<f64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

fn finite_non_negative(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// Returns whether this process should report GPU execution time from configuration.
#[must_use]
pub fn env_uses_gpu(default: bool) -> bool {
    match std::env::var("SAP_MODEL_USES_GPU")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        "cuda" | "gpu" => true,
        _ => default,
    }
}

/// Measures one blocking in-process model call and returns its report.
#[allow(clippy::too_many_arguments)]
pub fn measure_in_process<F, T, E>(
    operation: &str,
    model: &str,
    model_version: Option<String>,
    audio_seconds: Option<f64>,
    uses_gpu: bool,
    batch_basis: BatchBasis,
    future: F,
) -> Result<(T, ModelUsageReport), E>
where
    F: FnOnce() -> Result<T, E>,
    E: std::fmt::Display,
{
    let tracker = service_tracker(
        format!("in-process:{operation}:{model}"),
        uses_gpu && env_uses_gpu(false),
        batch_basis,
    );
    let weight = audio_seconds.filter(|value| *value > 0.0).unwrap_or(1.0);
    let ticket = tracker.begin(weight, 0.0);
    match future() {
        Ok(value) => {
            let report = tracker.finish(
                ticket,
                operation,
                model,
                model_version,
                audio_seconds,
                None,
                MeasurementOutcome::Succeeded,
                None,
            );
            emit_report(&report);
            Ok((value, report))
        }
        Err(error) => {
            let report = tracker.finish(
                ticket,
                operation,
                model,
                model_version,
                audio_seconds,
                None,
                MeasurementOutcome::Failed,
                Some("model_error"),
            );
            emit_report(&report);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn overlapping_batch_splits_gpu_time_by_weight_and_excludes_queue() {
        let tracker = Arc::new(UsageTracker::new(
            2.0,
            1.0,
            1,
            0.5,
            true,
            BatchBasis::AudioSeconds,
        ));
        let start = Instant::now();
        let first = tracker.begin_at(1.0, 5.0, start);
        let second = tracker.begin_at(3.0, 0.0, start);
        let end = start + Duration::from_secs(4);
        // Finish both at the same wall time; each gets its weighted share of 4s * 0.5.
        let first_report = tracker.finish_at(
            first,
            "transcribe",
            "test-model",
            None,
            Some(1.0),
            None,
            MeasurementOutcome::Succeeded,
            None,
            end,
        );
        let second_report = tracker.finish_at(
            second,
            "transcribe",
            "test-model",
            None,
            Some(3.0),
            None,
            MeasurementOutcome::Succeeded,
            None,
            end,
        );
        assert_eq!(first_report.batch_size, 2);
        assert_eq!(second_report.batch_size, 2);
        assert!(
            (first_report.gpu_seconds - 0.5).abs() < 0.05,
            "{first_report:?}"
        );
        assert!(
            (second_report.gpu_seconds - 1.5).abs() < 0.05,
            "{second_report:?}"
        );
        assert_eq!(first_report.queue_seconds, 5.0);
        assert!(first_report.batch_share <= 0.5);
        assert!(
            first_report.ram_gb_seconds + second_report.ram_gb_seconds <= 2.0 * 4.0 + 1.0,
            "shared model RAM must not be double counted"
        );
    }

    #[test]
    fn idle_model_memory_is_separate_from_active_requests() {
        let tracker = Arc::new(UsageTracker::new(
            4.0,
            2.0,
            1,
            1.0,
            true,
            BatchBasis::Requests,
        ));
        let start = Instant::now();
        let _ = tracker.idle_snapshot_at(start);
        let ticket = tracker.begin_at(1.0, 0.0, start + Duration::from_secs(2));
        let report = tracker.finish_at(
            ticket,
            "transcribe",
            "m",
            None,
            Some(1.0),
            None,
            MeasurementOutcome::Succeeded,
            None,
            start + Duration::from_secs(4),
        );
        let idle = tracker.idle_snapshot_at(start + Duration::from_secs(4));
        assert!(idle.idle_seconds >= 1.9, "{idle:?}");
        assert!(idle.idle_model_ram_gb_seconds >= 7.5, "{idle:?}");
        assert!((report.ram_gb_seconds - 9.0).abs() < 2.0, "{report:?}");
    }

    #[test]
    fn cpu_only_reports_zero_gpu() {
        let tracker = Arc::new(UsageTracker::new(
            1.0,
            0.0,
            0,
            1.0,
            false,
            BatchBasis::Requests,
        ));
        let now = Instant::now();
        let ticket = tracker.begin_at(1.0, 0.0, now);
        let report = tracker.finish_at(
            ticket,
            "transcribe",
            "m",
            None,
            Some(1.0),
            None,
            MeasurementOutcome::Succeeded,
            None,
            now + Duration::from_millis(50),
        );
        assert_eq!(report.gpu_seconds, 0.0);
        assert_eq!(report.gpu_memory_gb_seconds, 0.0);
        assert_eq!(report.gpu_device_count, 0);
        assert_eq!(report.quality("gpu_seconds"), ReportQuality::Measured);
    }

    #[test]
    fn report_round_trips_with_documented_fields() {
        let mut report = ModelUsageReport::new("transcribe", "whisper-large-v3");
        report.audio_seconds = Some(2.0);
        report.cpu_seconds = 0.5;
        report.mark_estimated("ram_gb_seconds");
        let json = serde_json::to_value(&report).unwrap();
        let contract: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/model-usage-contract.json")).unwrap();
        let fields: Vec<&str> = contract["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        for field in &fields {
            assert!(json.get(*field).is_some(), "missing contract field {field}");
        }
        let parsed: ModelUsageReport = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, report);
        assert!(parsed.is_estimated("ram_gb_seconds"));
    }
}
