//! Shared helpers for durable usage-ledger instrumentation.

use sap_domain::Transcript;

/// Estimates audio seconds from encoded byte size when no measured duration is available.
///
/// PCM/WAV is estimated at 32 kB/s (16 kHz mono 16-bit), other compressed audio at
/// 4 kB/s. Callers must mark records using this helper as `Estimated`.
#[must_use]
pub(crate) fn estimate_audio_seconds(bytes: u64, media_type: &str) -> f64 {
    let bytes_per_second = if media_type.contains("wav") || media_type.contains("pcm") {
        32_000_u64
    } else {
        4_000_u64
    };
    bytes as f64 / bytes_per_second as f64
}

/// Extracts the primary ASR model identity from transcript provenance.
#[must_use]
pub(crate) fn transcript_model(transcript: &Transcript) -> (Option<String>, Option<String>) {
    transcript
        .model_provenance
        .iter()
        .find(|entry| entry.purpose == sap_domain::ModelPurpose::Asr)
        .or_else(|| transcript.model_provenance.first())
        .map_or((None, None), |entry| {
            (Some(entry.model.clone()), Some(entry.version.clone()))
        })
}

/// Extracts a model identity from a transcriber.
#[must_use]
pub(crate) fn transcriber_model(
    transcriber: &dyn sap_processing::Transcriber,
) -> (Option<String>, Option<String>) {
    transcriber
        .models()
        .into_iter()
        .next()
        .map_or((None, None), |model| {
            (Some(model.model), Some(model.version))
        })
}

use std::sync::Arc;

use sap_domain::{
    OverheadCause, ResourceOwner, UsageBilling, UsageQuality, metered_operation, usage_dimensions,
};
use sap_store::{NewUsageRecord, Store};
use sap_telemetry::{MeasurementAttribution, MeasurementEvent, MeasurementSink};

/// Converts a measurement event's versioned model usage report into ledger rows.
#[must_use]
pub fn ledger_records_for_event(event: &MeasurementEvent) -> Vec<NewUsageRecord> {
    let Some(report) = &event.report else {
        return Vec::new();
    };
    let Some(attribution) = &event.attribution else {
        return Vec::new();
    };
    let (Some(tenant_id), Some(app_id)) = (attribution.tenant_id, attribution.app_id) else {
        return Vec::new();
    };
    let operation = if report.operation.is_empty() {
        event.operation.clone()
    } else {
        report.operation.clone()
    };
    let Some(spec) = metered_operation(&operation) else {
        return Vec::new();
    };
    let owner = ResourceOwner {
        tenant_id: sap_domain::TenantId(tenant_id),
        app_id: sap_domain::AppId(app_id),
    };
    let billing = match attribution
        .overhead_cause
        .as_deref()
        .and_then(parse_overhead_cause)
    {
        Some(cause) => UsageBilling::Overhead(cause),
        None => UsageBilling::Billable,
    };
    let prefix = attribution
        .key_prefix
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or("model");
    let identity = event
        .trace_id
        .as_deref()
        .zip(event.span_id.as_deref())
        .map(|(trace, span)| format!("{trace}:{span}"))
        .unwrap_or_else(|| {
            let mut parts = vec![prefix.to_owned()];
            if let Some(session_id) = attribution.session_id {
                parts.push(format!("s{}", session_id.0));
            }
            if let Some(conversation_id) = attribution.conversation_id {
                parts.push(format!("c{}", conversation_id.0));
            }
            parts.push(format!("a{}", attribution.attempt));
            if let Some(stage) = attribution.stage.as_deref() {
                parts.push(stage.to_owned());
            }
            format!("k:{}", parts.join(":"))
        });
    let sequence = report
        .streaming
        .as_ref()
        .map_or(0, |streaming| streaming.sequence);
    let model = if report.model.is_empty() {
        event.model.clone()
    } else {
        Some(report.model.clone())
    };
    let machine = attribution
        .machine
        .clone()
        .or_else(|| Some(sap_telemetry::machine_id()));
    let mut records = Vec::new();
    for quantity in report.quantities() {
        // Audio/characters/tokens are written by the operation-specific ledger
        // path; persist only computer resource dimensions through this seam.
        if matches!(
            quantity.dimension,
            usage_dimensions::AUDIO_SECONDS
                | usage_dimensions::CHARACTERS
                | usage_dimensions::TOKENS
        ) {
            continue;
        }
        if !spec.dimensions.contains(&quantity.dimension) {
            continue;
        }
        if !quantity.amount.is_finite() || quantity.amount <= 0.0 {
            continue;
        }
        let quality = match quantity.quality {
            sap_telemetry::ReportQuality::Measured => UsageQuality::Measured,
            sap_telemetry::ReportQuality::Estimated => UsageQuality::Estimated,
        };
        let mut record = NewUsageRecord::new(
            owner,
            operation.clone(),
            quantity.dimension,
            quantity.amount,
            quality,
        )
        .key(format!(
            "{prefix}:{operation}:{identity}:{sequence}:{}:{}:{}",
            report.model,
            report.model_version.as_deref().unwrap_or(""),
            quantity.dimension
        ))
        .model(model.clone(), report.model_version.clone());
        record.attempt = attribution.attempt.max(0);
        if let Some(user_ref) = attribution.user_ref.as_deref() {
            record = record.user_ref(Some(user_ref));
        }
        if let Some(user_id) = attribution.app_user_id {
            record = record.app_user_id(user_id);
        }
        if let Some(recording_id) = attribution.recording_id {
            record = record.recording(recording_id);
        }
        if let Some(session_id) = attribution.session_id {
            record = record.session(session_id);
        }
        if let Some(conversation_id) = attribution.conversation_id {
            record = record.conversation(conversation_id);
        }
        if let Some(job_id) = attribution.job_id {
            record = record.job(job_id);
        }
        if let Some(kind) = attribution.resource_kind.as_deref()
            && let Some(id) = attribution.resource_id
        {
            record = record.resource(kind, id);
        }
        if let Some(stage) = attribution.stage.as_deref() {
            record = record.stage(stage, attribution.attempt.max(0));
        }
        if let Some(machine) = machine.as_deref() {
            record = record.machine(machine);
        }
        if let Some(trace_id) = event.trace_id.as_deref() {
            record = record.trace_id(trace_id);
        }
        if let Some(error_type) = report.error_type.as_deref() {
            record = record.error_type(error_type);
        }
        if billing != UsageBilling::Billable {
            record = record.overhead(
                billing
                    .overhead_cause()
                    .unwrap_or(OverheadCause::FailedAttempt),
            );
        }
        records.push(record);
    }
    records
}

fn parse_overhead_cause(value: &str) -> Option<OverheadCause> {
    match value {
        "failed_attempt" => Some(OverheadCause::FailedAttempt),
        "shadow_model" => Some(OverheadCause::ShadowModel),
        "reembedding" => Some(OverheadCause::Reembedding),
        "evaluation" => Some(OverheadCause::Evaluation),
        "email" => Some(OverheadCause::Email),
        "shared_service" => Some(OverheadCause::SharedService),
        _ => None,
    }
}

/// Asynchronous ledger writer fed by the measurement seam.
pub(crate) struct LedgerMeasurementSink {
    sender: tokio::sync::mpsc::UnboundedSender<NewUsageRecord>,
}

impl MeasurementSink for LedgerMeasurementSink {
    fn record(&self, event: &MeasurementEvent) -> Result<(), String> {
        for record in ledger_records_for_event(event) {
            self.sender
                .send(record)
                .map_err(|_| "usage ledger writer closed".to_owned())?;
        }
        Ok(())
    }
}

/// Registers the durable usage-ledger sink on the process telemetry handle.
pub fn install_ledger_sink(store: Store) {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<NewUsageRecord>();
    let sink = Arc::new(LedgerMeasurementSink { sender });
    sap_telemetry::global().set_measurement_sink(sink);
    tokio::spawn(async move {
        while let Some(record) = receiver.recv().await {
            if let Err(error) = store.append_usage_record(&record).await {
                tracing::warn!(%error, operation = %record.operation, dimension = %record.dimension, "failed to append model usage");
            }
        }
    });
}

/// Builds a measurement attribution from a claimed job.
#[must_use]
pub(crate) fn job_attribution(
    claim: &sap_store::Claim,
    user_ref: Option<&str>,
    session_id: Option<uuid::Uuid>,
    stage: &str,
) -> MeasurementAttribution {
    MeasurementAttribution {
        tenant_id: Some(claim.resource_owner.tenant_id.0),
        app_id: Some(claim.resource_owner.app_id.0),
        user_ref: user_ref.map(str::to_owned),
        session_id,
        job_id: Some(claim.job_id.0),
        stage: Some(stage.to_owned()),
        attempt: claim.attempts,
        machine: Some(sap_telemetry::machine_id()),
        key_prefix: Some(format!("job:{}:{}", claim.job_id.0, claim.work_id.0)),
        ..MeasurementAttribution::default()
    }
}

/// Tests for report-to-ledger mapping.
#[cfg(test)]
mod tests {
    use super::*;
    use sap_telemetry::{
        BatchBasis, MeasurementOutcome, MeasurementUnit, ModelUsageReport,
        measurement::{MeasurementEvent, MeasurementOutcome as Outcome},
    };

    #[test]
    fn event_report_maps_computer_dimensions_with_idempotent_keys() {
        let mut report = ModelUsageReport::new("transcribe", "m1");
        report.outcome = MeasurementOutcome::Succeeded;
        report.audio_seconds = Some(4.0);
        report.gpu_seconds = 0.5;
        report.gpu_memory_gb_seconds = 0.25;
        report.cpu_seconds = 0.75;
        report.ram_gb_seconds = 1.5;
        report.machine_seconds = 0.25;
        report.mark_estimated("cpu_seconds");
        report.batch_basis = BatchBasis::AudioSeconds;
        let mut event = MeasurementEvent::new(
            "transcribe",
            Some("m1".into()),
            4.0,
            MeasurementUnit::AudioSeconds,
            Outcome::Succeeded,
            None,
        );
        event.report = Some(report);
        event.attribution = Some(MeasurementAttribution {
            tenant_id: Some(uuid::Uuid::new_v4()),
            app_id: Some(uuid::Uuid::new_v4()),
            job_id: Some(uuid::Uuid::new_v4()),
            machine: Some("machine-a".into()),
            key_prefix: Some("job:1:2".into()),
            stage: Some("transcribe".into()),
            attempt: 1,
            ..MeasurementAttribution::default()
        });
        let first = ledger_records_for_event(&event);
        let second = ledger_records_for_event(&event);
        assert_eq!(first.len(), 5);
        assert!(first.iter().all(|r| r.dimension != "audio_seconds"));
        for (a, b) in first.iter().zip(second.iter()) {
            assert_eq!(a.idempotency_key, b.idempotency_key);
            assert_eq!(a.machine.as_deref(), Some("machine-a"));
        }
        let cpu = first.iter().find(|r| r.dimension == "cpu_seconds").unwrap();
        assert_eq!(cpu.quality, UsageQuality::Estimated);
        assert_eq!(cpu.operation, "transcribe");
    }
}
