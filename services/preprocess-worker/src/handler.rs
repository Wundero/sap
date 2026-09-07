use anyhow::{Context, Result};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_audio::io;
use sap_audio::snr;
use sap_audio::vad::VadDetector;
use sap_core::types::{KeytermEntry, SpeakerCountRange, TranscriptionRequest};
use sap_queue::messages::{DiarizeMessage, PreprocessMessage, TranscribeMessage};
use sap_queue::streams::{Q_DIARIZE, Q_TRANSCRIBE_PRIMARY};
use sap_redis::producer::StreamProducer;

/// Process a preprocess message: run VAD, write speech segments,
/// update job state, and fan out to diarize + transcribe-primary queues.
///
/// # Errors
///
/// Returns an error if audio I/O, VAD, file writing, Redis operations, or
/// downstream enqueue fails.
pub async fn process(
    msg: PreprocessMessage,
    shared_volume: &str,
    producer: &mut StreamProducer,
    conn: &mut ConnectionManager,
) -> Result<()> {
    let job_id_str = msg.job_id.to_string();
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

        // Still fan out to downstream stages
        let diarize_msg = DiarizeMessage {
            job_id: msg.job_id,
            audio_path: msg.audio_path.clone(),
            num_speakers: speaker_count_hint(&request.num_speakers),
        };
        producer
            .enqueue(Q_DIARIZE, &diarize_msg)
            .await
            .context("enqueue diarize")?;

        let transcribe_msg = TranscribeMessage {
            job_id: msg.job_id,
            audio_path: msg.audio_path.clone(),
            keyterms: keyterm_strings(&request.keyterms),
        };
        producer
            .enqueue(Q_TRANSCRIBE_PRIMARY, &transcribe_msg)
            .await
            .context("enqueue transcribe-primary")?;

        return Ok(());
    }

    // 1. Read audio
    let audio = io::read_audio(&msg.audio_path).map_err(|e| anyhow::anyhow!("read audio: {e}"))?;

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
    let diarize_msg = DiarizeMessage {
        job_id: msg.job_id,
        audio_path: msg.audio_path.clone(),
        num_speakers: speaker_count_hint(&request.num_speakers),
    };
    producer
        .enqueue(Q_DIARIZE, &diarize_msg)
        .await
        .context("enqueue diarize")?;

    let transcribe_msg = TranscribeMessage {
        job_id: msg.job_id,
        audio_path: msg.audio_path.clone(),
        keyterms: keyterm_strings(&request.keyterms),
    };
    producer
        .enqueue(Q_TRANSCRIBE_PRIMARY, &transcribe_msg)
        .await
        .context("enqueue transcribe-primary")?;

    Ok(())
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
    }
}

/// Collapse a V2 `{min,max}` speaker range into the legacy single-count hint
/// carried by [`DiarizeMessage`].
///
/// Transitional mapping until Task 7 threads the full range through the
/// diarization message: an exact-fixed range (`min == max`) yields that count;
/// any genuinely bounded range (which the legacy message cannot express)
/// yields `None`, letting the diarization service auto-detect.
#[must_use]
fn speaker_count_hint(range: &Option<SpeakerCountRange>) -> Option<u32> {
    match range {
        Some(SpeakerCountRange {
            min: Some(min),
            max: Some(max),
        }) if min == max => Some(*min),
        _ => None,
    }
}

/// Map V2 keyterm entries to the plain canonical strings expected by the
/// legacy [`TranscribeMessage`] (`None` in, `None` out).
///
/// Transitional mapping until Task 3 threads the richer entries through:
/// each entry contributes its canonical spelling (`{keys}` groups resolve to
/// their longest variant).
#[must_use]
fn keyterm_strings(entries: &Option<Vec<KeytermEntry>>) -> Option<Vec<String>> {
    entries
        .as_ref()
        .map(|es| es.iter().map(KeytermEntry::canonical).collect())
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
