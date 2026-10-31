use anyhow::{Context, Result};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_audio::io;
use sap_audio::snr;
use sap_audio::vad::VadDetector;
use sap_core::types::TranscriptionRequest;
use sap_queue::messages::{DiarizeChannel, DiarizeMessage, PreprocessMessage, TranscribeMessage};
use sap_queue::streams::{Q_DIARIZE, Q_TRANSCRIBE_PRIMARY};
use sap_redis::producer::StreamProducer;
use std::time::Instant;
use tracing::Instrument;

/// Process a preprocess message: run VAD, write speech segments,
/// update job state, and fan out to diarize + transcribe-primary queues.
///
/// # Errors
///
/// Returns an error if audio I/O, VAD, file writing, Redis operations, or
/// downstream enqueue fails.
pub async fn process(
    mut msg: PreprocessMessage,
    shared_volume: &str,
    producer: &mut StreamProducer,
    conn: &mut ConnectionManager,
) -> Result<()> {
    let start = Instant::now();
    let job_id_str = msg.job_id.to_string();
    let ctx = msg.usage_context.clone();
    let span = sap_otel::span("preprocess", &job_id_str, &ctx);

    async move {
        let job_key = format!("job:{}", job_id_str);

        // Read the stored transcription request (set by the gateway). Missing or
        // malformed JSON falls back to a request with no speaker/keyterm hints.
        let request_json: Option<String> = cmd("HGET")
            .arg(&job_key)
            .arg("request_json")
            .query_async(conn)
            .await
            .context("read request_json")?;
        let request: TranscriptionRequest = request_json
            .as_deref()
            .map(|json| serde_json::from_str(json).unwrap_or_else(|_| fallback_request()))
            .unwrap_or_else(fallback_request);

        // Check if preprocess already done (idempotency guard)
        let done: Option<String> = conn
            .hget(&job_key, "preprocess_done")
            .await
            .context("check preprocess_done")?;
        if done.as_deref() == Some("1") {
            tracing::info!(
                job_id = %job_id_str,
                "preprocess already done, skipping VAD but still fanning out"
            );

            let elapsed = start.elapsed();
            msg.usage.record_stage("preprocess", elapsed);
            sap_otel::usage_meter().record_stage(
                &job_id_str,
                &msg.usage_context,
                "preprocess",
                elapsed,
            );

            // Still fan out to downstream stages
            let diarize_channels =
                build_diarize_channels(&request, shared_volume, &job_id_str, &msg.audio_path)?;
            let diarize_msg = DiarizeMessage {
                job_id: msg.job_id,
                audio_path: msg.audio_path.clone(),
                num_speakers: request.num_speakers.clone(),
                channels: diarize_channels,
                usage_context: msg.usage_context.clone(),
                usage: msg.usage.clone(),
            };
            producer
                .enqueue(Q_DIARIZE, &diarize_msg)
                .await
                .context("enqueue diarize")?;

            let transcribe_msg = TranscribeMessage {
                job_id: msg.job_id,
                audio_path: msg.audio_path.clone(),
                keyterms: request.keyterms.clone(),
                prompt: request.prompt.clone(),
                usage_context: msg.usage_context.clone(),
                usage: msg.usage.clone(),
            };
            producer
                .enqueue(Q_TRANSCRIBE_PRIMARY, &transcribe_msg)
                .await
                .context("enqueue transcribe-primary")?;

            return Ok(());
        }

        // 1. Read audio
        let audio =
            io::read_audio(&msg.audio_path).map_err(|e| anyhow::anyhow!("read audio: {e}"))?;

        // 2. Run VAD
        let detector = VadDetector::new();
        let segments = detector.detect_speech(&audio);

        // 3. Write segment WAV files and store per-segment metadata
        let seg_dir = format!("{}/{}/segments", shared_volume, job_id_str);
        if !segments.is_empty() {
            std::fs::create_dir_all(&seg_dir).context("create segments dir")?;
        }

        let mut segment_snrs: Vec<f64> = Vec::with_capacity(segments.len());
        for (n, seg) in segments.iter().enumerate() {
            let start_sample = (seg.start * f64::from(audio.sample_rate)) as usize;
            let end_sample = (seg.end * f64::from(audio.sample_rate)) as usize;
            let seg_path = format!("{}/seg_{}.wav", seg_dir, n);
            io::write_segment(&seg_path, &audio, start_sample, end_sample)
                .map_err(|e| anyhow::anyhow!("write segment: {e}"))?;

            let seg_snr =
                snr::estimate_snr(&audio.samples, std::slice::from_ref(seg), audio.sample_rate);
            segment_snrs.push(seg_snr);

            hset_f64(conn, &job_key, (format!("segment:{n}:start"), seg.start)).await?;
            hset_f64(conn, &job_key, (format!("segment:{n}:end"), seg.end)).await?;
            hset_f64(conn, &job_key, (format!("segment:{n}:snr"), seg_snr)).await?;
        }

        // 4. Update job hash — HSETNX for done flag (idempotent), HSET for count
        cmd("HSETNX")
            .arg(&job_key)
            .arg("preprocess_done")
            .arg("1")
            .query_async::<_, i64>(conn)
            .await
            .context("hsetnx preprocess_done")?;

        cmd("HSET")
            .arg(&job_key)
            .arg("segment_count")
            .arg(segments.len())
            .query_async::<_, i64>(conn)
            .await
            .context("hset segment_count")?;

        // 5. Aggregate SNR stats across segments
        if !segments.is_empty() {
            let snr_min = segment_snrs.iter().copied().fold(f64::INFINITY, f64::min);
            let snr_max = segment_snrs
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            let snr_avg = segment_snrs.iter().sum::<f64>() / segment_snrs.len() as f64;
            hset_f64(conn, &job_key, ("overall_snr_min".to_string(), snr_min)).await?;
            hset_f64(conn, &job_key, ("overall_snr_max".to_string(), snr_max)).await?;
            hset_f64(conn, &job_key, ("overall_snr_avg".to_string(), snr_avg)).await?;
        }

        // 6. Fan-out to downstream queues
        let elapsed = start.elapsed();
        msg.usage.record_stage("preprocess", elapsed);
        sap_otel::usage_meter().record_stage(
            &job_id_str,
            &msg.usage_context,
            "preprocess",
            elapsed,
        );

        let diarize_channels =
            build_diarize_channels(&request, shared_volume, &job_id_str, &msg.audio_path)?;
        let diarize_msg = DiarizeMessage {
            job_id: msg.job_id,
            audio_path: msg.audio_path.clone(),
            num_speakers: request.num_speakers.clone(),
            channels: diarize_channels,
            usage_context: msg.usage_context.clone(),
            usage: msg.usage.clone(),
        };
        producer
            .enqueue(Q_DIARIZE, &diarize_msg)
            .await
            .context("enqueue diarize")?;

        let transcribe_msg = TranscribeMessage {
            job_id: msg.job_id,
            audio_path: msg.audio_path.clone(),
            keyterms: request.keyterms.clone(),
            prompt: request.prompt.clone(),
            usage_context: msg.usage_context.clone(),
            usage: msg.usage.clone(),
        };
        producer
            .enqueue(Q_TRANSCRIBE_PRIMARY, &transcribe_msg)
            .await
            .context("enqueue transcribe-primary")?;

        Ok(())
    }
    .instrument(span)
    .await
}

/// Build the per-channel diarization target list for multi-channel audio.
///
/// Reads the channel count (and deinterleaved samples) from `audio_path`,
/// splitting into one mono WAV per channel under
/// `{shared_volume}/{job_id}/channels/ch_{i}.wav`. Returns `None` for
/// single-channel audio, which keeps the pre-existing single-file diarization
/// path. Per-channel speaker counts come from
/// `request.channel_speakers[i].num_speakers` when present, falling back to the
/// request's top-level `num_speakers`.
///
/// `channel_speakers` is only honored when the audio is genuinely
/// multi-channel: mono audio with a `channel_speakers` list is ignored.
fn build_diarize_channels(
    request: &TranscriptionRequest,
    shared_volume: &str,
    job_id_str: &str,
    audio_path: &str,
) -> Result<Option<Vec<DiarizeChannel>>> {
    let (sample_rate, planar) =
        io::read_channels(audio_path).map_err(|e| anyhow::anyhow!("read channels: {e}"))?;
    let channel_count = planar.len();
    if channel_count <= 1 {
        return Ok(None);
    }

    let channels_dir = format!("{shared_volume}/{job_id_str}/channels");
    std::fs::create_dir_all(&channels_dir).context("create channels dir")?;

    let mut out = Vec::with_capacity(channel_count);
    for (i, samples) in planar.iter().enumerate() {
        let ch_path = format!("{channels_dir}/ch_{i}.wav");
        io::write_wav(&ch_path, samples, sample_rate)
            .map_err(|e| anyhow::anyhow!("write channel {i} wav: {e}"))?;
        let num_speakers = request
            .channel_speakers
            .as_ref()
            .and_then(|cs| cs.get(i))
            .and_then(|c| c.num_speakers.clone())
            .or_else(|| request.num_speakers.clone());
        out.push(DiarizeChannel {
            audio_path: ch_path,
            num_speakers,
        });
    }
    Ok(Some(out))
}

/// Fallback request used when the job's stored `request_json` is missing or
/// cannot be parsed.
#[must_use]
fn fallback_request() -> TranscriptionRequest {
    TranscriptionRequest {
        audio_path: String::new(),
        num_speakers: None,
        keyterms: None,
        language: None,
        webhook_url: None,
        escalation_width: None,
        escalation_threshold: None,
        snr_threshold: None,
        qa_flag_threshold: None,
        speaker_source: None,
        prompt: None,
        find_replace: None,
        mode: None,
        filter_filler_words: false,
        speaker_labels: None,
        replace_labels_in_transcript: true,
        channel_speakers: None,
        external_id: None,
        metadata: None,
    }
}

/// Store a single `f64` field in the job hash.
async fn hset_f64(
    conn: &mut ConnectionManager,
    job_key: &str,
    (field, value): (String, f64),
) -> Result<()> {
    cmd("HSET")
        .arg(job_key)
        .arg(&field)
        .arg(value)
        .query_async::<_, i64>(conn)
        .await
        .with_context(|| format!("hset {field}"))?;
    Ok(())
}
