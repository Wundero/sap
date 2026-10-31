//! Escalate-reconcile handler.
//!
//! Reads segments from the job hash and either clears escalate-reconcile
//! fields (`escalation_width == 0` passthrough), runs the secondary ASR model
//! on segments that fail the escalation gate (`escalation_width == 1`), or
//! runs secondary + tertiary ASR and reconciles the three transcripts with
//! ROVER voting (`escalation_width == 2`).
//!
//! An idempotency guard checks the `escalate_reconcile_done` flag before any
//! work. If already set, the handler still enqueues a downstream
//! [`SpeakerLabelMessage`] (harmless duplicate) so the pipeline does not stall,
//! but skips all segment processing.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{
    ChannelSpeakers, Hypothesis, Segment, SpeakerCountRange, SpeakerSource, TranscriptionRequest,
};
use sap_model::asr_secondary::{AsrSecondaryClient, SecondaryTranscriptResult};
use sap_model::asr_tertiary::AsrTertiaryClient;
use sap_queue::messages::{EscalateReconcileMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_SPEAKER_LABEL;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use tracing::{Instrument, info, warn};

use crate::gate::{DEFAULT_ESCALATION_THRESHOLD, DEFAULT_SNR_THRESHOLD_DB, should_escalate};
use crate::qa::DEFAULT_QA_FLAG_THRESHOLD;
use crate::reconcile::{
    reconcile_confidence_select, reconcile_confidence_select_with_tertiary, reconcile_rover,
};
use sap_core::usage::{UsageAccumulator, UsageContext};

/// Process one escalate-reconcile message.
///
/// Opens the `escalate_reconcile` span, then records per-model and stage usage
/// into `msg.usage` and the OTel meter while running the secondary/tertiary
/// models. The accumulated usage is forwarded to the speaker-label stage.
///
/// # Errors
///
/// Returns an error if reading or storing job state, or enqueueing the
/// downstream message, fails.
pub async fn process(
    conn: &ConnectionManager,
    msg: EscalateReconcileMessage,
    secondary: &dyn AsrSecondaryClient,
    tertiary: &dyn AsrTertiaryClient,
    shared_volume: &str,
) -> Result<()> {
    let job_id_str = msg.job_id.to_string();
    let span = sap_otel::span("escalate_reconcile", &job_id_str, &msg.usage_context);
    process_inner(conn, msg, secondary, tertiary, shared_volume)
        .instrument(span)
        .await
}

/// The span-instrumented body of [`process`], owning the message so it can
/// mutate `msg.usage`.
async fn process_inner(
    conn: &ConnectionManager,
    mut msg: EscalateReconcileMessage,
    secondary: &dyn AsrSecondaryClient,
    tertiary: &dyn AsrTertiaryClient,
    shared_volume: &str,
) -> Result<()> {
    let job_id = msg.job_id.to_string();
    let job_key = format!("job:{job_id}");
    let stage_start = Instant::now();

    let mut guard_state = JobState::new(conn.clone());
    let request_json: Option<String> = guard_state
        .hget(&job_id, "request_json")
        .await
        .context("read request_json")?;
    let request = request_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<TranscriptionRequest>(s).ok());

    let (escalation_threshold, snr_threshold, qa_flag_threshold) = request
        .as_ref()
        .map(|r| {
            (
                r.escalation_threshold
                    .unwrap_or(DEFAULT_ESCALATION_THRESHOLD),
                r.snr_threshold.unwrap_or(DEFAULT_SNR_THRESHOLD_DB),
                r.qa_flag_threshold.unwrap_or(DEFAULT_QA_FLAG_THRESHOLD),
            )
        })
        .unwrap_or((
            DEFAULT_ESCALATION_THRESHOLD,
            DEFAULT_SNR_THRESHOLD_DB,
            DEFAULT_QA_FLAG_THRESHOLD,
        ));
    let speaker_source = request.as_ref().and_then(|r| r.speaker_source.clone());
    let num_speakers = request.as_ref().and_then(|r| r.num_speakers.clone());
    let channel_speakers = request.as_ref().and_then(|r| r.channel_speakers.clone());
    let speaker_labels = request.as_ref().and_then(|r| r.speaker_labels.clone());
    let replace_labels_in_transcript = request
        .as_ref()
        .is_none_or(|r| r.replace_labels_in_transcript);

    let done: Option<String> = guard_state
        .hget(&job_id, "escalate_reconcile_done")
        .await
        .context("read escalate_reconcile_done flag")?;
    if done.as_deref() == Some("1") {
        info!(
            job_id = %job_id,
            "escalate-reconcile already done, replaying speaker-label"
        );
        record_stage(&mut msg, &job_id, stage_start.elapsed());
        enqueue_speaker_label(
            conn,
            &msg,
            speaker_source,
            num_speakers,
            channel_speakers,
            speaker_labels,
            replace_labels_in_transcript,
        )
        .await?;
        return Ok(());
    }

    let mut job_state = JobState::new(conn.clone());
    let segments = job_state
        .get_segments(&job_id)
        .await
        .context("read segments")?;

    let audio_path = format!("{shared_volume}/{job_id}/original.wav");

    let mut recorder = UsageRecorder {
        job_id: &job_id,
        ctx: &msg.usage_context,
        usage: &mut msg.usage,
    };

    let processed = match msg.escalation_width {
        0 => process_width0(segments),
        1 => {
            process_width1(
                segments,
                secondary,
                &audio_path,
                escalation_threshold,
                snr_threshold,
                qa_flag_threshold,
                &mut recorder,
            )
            .await?
        }
        2 => {
            process_width2(
                segments,
                secondary,
                tertiary,
                &audio_path,
                escalation_threshold,
                snr_threshold,
                qa_flag_threshold,
                &mut recorder,
            )
            .await?
        }
        w => return Err(anyhow::anyhow!("unsupported escalation_width: {w}")),
    };

    let json = serde_json::to_string(&processed).context("serialize processed segments")?;
    let mut write_conn = conn.clone();
    cmd("HSET")
        .arg(&job_key)
        .arg("segments")
        .arg(&json)
        .query_async::<_, i64>(&mut write_conn)
        .await
        .context("store processed segments")?;

    record_stage(&mut msg, &job_id, stage_start.elapsed());
    enqueue_speaker_label(
        conn,
        &msg,
        speaker_source,
        num_speakers,
        channel_speakers,
        speaker_labels,
        replace_labels_in_transcript,
    )
    .await?;

    let mut done_state = JobState::new(conn.clone());
    done_state
        .hsetnx_done(&job_id, "escalate_reconcile")
        .await
        .context("set escalate_reconcile_done flag")?;

    info!(job_id = %job_id, "escalate-reconcile complete");
    Ok(())
}

/// Bundles the recording targets threaded into per-segment helpers: the
/// in-message [`UsageAccumulator`] plus the process-wide OTel meter, keyed by
/// run id and usage context.
struct UsageRecorder<'a> {
    job_id: &'a str,
    ctx: &'a UsageContext,
    usage: &'a mut UsageAccumulator,
}

impl UsageRecorder<'_> {
    /// Record one secondary/tertiary model call (audio + wall time).
    fn record_model(
        &mut self,
        model: &str,
        version: &str,
        audio_seconds: f64,
        audio_bytes: u64,
        duration: Duration,
    ) {
        self.usage
            .record_model(model, version, audio_seconds, audio_bytes, duration);
        sap_otel::usage_meter().record_model(
            self.job_id,
            self.ctx,
            model,
            version,
            audio_seconds,
            audio_bytes,
            duration,
        );
    }

    /// Record one escalation event.
    fn record_escalation(&mut self) {
        self.usage.escalations += 1;
        sap_otel::usage_meter().record_escalations(self.job_id, self.ctx, 1);
    }
}

/// Record the total `escalate_reconcile` stage duration into both the
/// accumulator and the OTel meter.
fn record_stage(msg: &mut EscalateReconcileMessage, job_id: &str, elapsed: Duration) {
    msg.usage.record_stage("escalate_reconcile", elapsed);
    sap_otel::usage_meter().record_stage(job_id, &msg.usage_context, "escalate_reconcile", elapsed);
}

/// Width 0: clear escalate-reconcile fields on every segment.
fn process_width0(segments: Vec<Segment>) -> Vec<Segment> {
    segments
        .into_iter()
        .map(|mut segment| {
            clear_escalate_fields(&mut segment);
            segment
        })
        .collect()
}

/// Width 1: run the secondary ASR model on segments that fail the gate.
async fn process_width1(
    segments: Vec<Segment>,
    secondary: &dyn AsrSecondaryClient,
    audio_path: &str,
    escalation_threshold: f64,
    snr_threshold: f64,
    qa_flag_threshold: f64,
    recorder: &mut UsageRecorder<'_>,
) -> Result<Vec<Segment>> {
    let mut out = Vec::with_capacity(segments.len());
    for mut segment in segments {
        if should_escalate(
            segment.confidence,
            segment.snr,
            escalation_threshold,
            snr_threshold,
        ) {
            recorder.record_escalation();
            match transcribe_secondary(secondary, audio_path, &segment, recorder).await {
                Ok(secondary_result) => {
                    segment =
                        reconcile_confidence_select(&segment, &secondary_result, qa_flag_threshold);
                }
                Err(err) => {
                    warn!(
                        job_id = recorder.job_id,
                        start = segment.start,
                        error = %err,
                        "secondary transcription failed"
                    );
                    segment.escalated = true;
                    segment.escalation_failed = true;
                    segment.hypotheses = Some(vec![Hypothesis {
                        model: "asr-primary".into(),
                        text: segment.text.clone(),
                        confidence: segment.confidence,
                    }]);
                }
            }
        } else {
            clear_escalate_fields(&mut segment);
        }
        out.push(segment);
    }
    Ok(out)
}

/// Width 2: run secondary + tertiary ASR and reconcile via ROVER voting.
#[allow(clippy::too_many_arguments)]
async fn process_width2(
    segments: Vec<Segment>,
    secondary: &dyn AsrSecondaryClient,
    tertiary: &dyn AsrTertiaryClient,
    audio_path: &str,
    escalation_threshold: f64,
    snr_threshold: f64,
    qa_flag_threshold: f64,
    recorder: &mut UsageRecorder<'_>,
) -> Result<Vec<Segment>> {
    let mut out = Vec::with_capacity(segments.len());
    for segment in segments {
        let processed = if should_escalate(
            segment.confidence,
            segment.snr,
            escalation_threshold,
            snr_threshold,
        ) {
            recorder.record_escalation();
            handle_escalated_segment_width2(
                &segment,
                audio_path,
                secondary,
                tertiary,
                qa_flag_threshold,
                recorder,
            )
            .await
        } else {
            let mut cleared = segment;
            clear_escalate_fields(&mut cleared);
            cleared
        };
        out.push(processed);
    }
    Ok(out)
}

/// Clear the escalate-reconcile fields on a segment.
fn clear_escalate_fields(segment: &mut Segment) {
    segment.escalated = false;
    segment.escalation_failed = false;
    segment.agreement_score = None;
    segment.flagged_for_review = false;
    segment.hypotheses = None;
    segment.contested_spans = None;
}

/// Slice one segment's audio, run secondary + tertiary ASR in parallel, and
/// reconcile the three transcripts.
async fn handle_escalated_segment_width2(
    segment: &Segment,
    audio_path: &str,
    secondary: &dyn AsrSecondaryClient,
    tertiary: &dyn AsrTertiaryClient,
    qa_flag_threshold: f64,
    recorder: &mut UsageRecorder<'_>,
) -> Segment {
    let audio = match slice_segment_audio(audio_path, segment) {
        Ok(audio) => audio,
        Err(err) => {
            warn!(error = %err, "secondary/tertiary audio slicing failed");
            let mut out = segment.clone();
            out.escalated = true;
            out.escalation_failed = true;
            out.hypotheses = Some(vec![Hypothesis {
                model: "asr-primary".into(),
                text: segment.text.clone(),
                confidence: segment.confidence,
            }]);
            return out;
        }
    };

    let audio_seconds = segment.end - segment.start;
    let audio_bytes = audio.len() as u64;

    let secondary_started = Instant::now();
    let tertiary_started = Instant::now();
    let secondary_fut = secondary.transcribe_segment(&audio, &segment.language);
    let tertiary_fut = tertiary.transcribe_segment(&audio, &segment.language);

    let ((secondary_result, secondary_elapsed), (tertiary_result, tertiary_elapsed)) = tokio::join!(
        async move {
            let result = secondary_fut.await;
            (result, secondary_started.elapsed())
        },
        async move {
            let result = tertiary_fut.await;
            (result, tertiary_started.elapsed())
        },
    );

    recorder.record_model(
        "whisper-large-v3",
        "",
        audio_seconds,
        audio_bytes,
        secondary_elapsed,
    );
    recorder.record_model(
        "parakeet-tdt",
        "",
        audio_seconds,
        audio_bytes,
        tertiary_elapsed,
    );

    match (secondary_result, tertiary_result) {
        (Ok(sec), Ok(tert)) => reconcile_rover(segment, &sec, &tert, qa_flag_threshold),
        (Ok(sec), Err(e)) => {
            tracing::warn!(error = %e, "Tertiary ASR failed, falling back to width=1");
            reconcile_confidence_select(segment, &sec, qa_flag_threshold)
        }
        (Err(e), Ok(tert)) => {
            tracing::warn!(error = %e, "Secondary ASR failed, using tertiary for width=1");
            reconcile_confidence_select_with_tertiary(segment, &tert, qa_flag_threshold)
        }
        (Err(e1), Err(e2)) => {
            tracing::error!(
                secondary_error = %e1,
                tertiary_error = %e2,
                "Both secondary and tertiary ASR failed"
            );
            let mut out = segment.clone();
            out.escalated = true;
            out.escalation_failed = true;
            out.hypotheses = Some(vec![Hypothesis {
                model: "asr-primary".into(),
                text: segment.text.clone(),
                confidence: segment.confidence,
            }]);
            out
        }
    }
}

/// Read the original WAV for a job, slice out one segment, transcribe it, and
/// record the model call into the usage accumulator + OTel meter.
async fn transcribe_secondary(
    client: &dyn AsrSecondaryClient,
    audio_path: &str,
    segment: &Segment,
    recorder: &mut UsageRecorder<'_>,
) -> Result<SecondaryTranscriptResult> {
    let wav_bytes = slice_segment_audio(audio_path, segment)?;
    let started = Instant::now();
    let result = client
        .transcribe_segment(&wav_bytes, &segment.language)
        .await;
    recorder.record_model(
        "whisper-large-v3",
        "",
        segment.end - segment.start,
        wav_bytes.len() as u64,
        started.elapsed(),
    );
    result.map_err(anyhow::Error::msg)
}

/// Read the original WAV, slice out one segment, and re-encode it as 16-bit mono WAV.
fn slice_segment_audio(audio_path: &str, segment: &Segment) -> anyhow::Result<Vec<u8>> {
    let audio = sap_audio::io::read_audio(audio_path)
        .map_err(|e| anyhow::anyhow!("read original audio {audio_path}: {e}"))?;
    let total = audio.samples.len();
    let start = ((segment.start * f64::from(audio.sample_rate)) as usize).min(total);
    let end = ((segment.end * f64::from(audio.sample_rate)) as usize).min(total);
    let start = start.min(end);

    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: audio.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(&mut cursor, spec)
            .map_err(|e| anyhow::anyhow!("WAV writer: {e}"))?;
        for &sample in &audio.samples[start..end] {
            writer
                .write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .map_err(|e| anyhow::anyhow!("WAV sample write: {e}"))?;
        }
        writer
            .finalize()
            .map_err(|e| anyhow::anyhow!("WAV finalize: {e}"))?;
    }
    Ok(cursor.into_inner())
}

/// Enqueue a [`SpeakerLabelMessage`] carrying the request's speaker source,
/// speaker-count bounds, per-channel config, label overrides, the
/// in-transcript name-replacement flag, and the usage accumulated so far.
async fn enqueue_speaker_label(
    conn: &ConnectionManager,
    msg: &EscalateReconcileMessage,
    speaker_source: Option<SpeakerSource>,
    num_speakers: Option<SpeakerCountRange>,
    channel_speakers: Option<Vec<ChannelSpeakers>>,
    speaker_labels: Option<HashMap<String, String>>,
    replace_labels_in_transcript: bool,
) -> Result<()> {
    let mut producer = StreamProducer::new(conn.clone());
    producer
        .enqueue(
            Q_SPEAKER_LABEL,
            &SpeakerLabelMessage {
                job_id: msg.job_id,
                speaker_source,
                num_speakers,
                channel_speakers,
                speaker_labels,
                replace_labels_in_transcript,
                usage_context: msg.usage_context.clone(),
                usage: msg.usage.clone(),
            },
        )
        .await
        .context("enqueue speaker-label")?;
    Ok(())
}
