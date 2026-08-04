use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::cmd;
use redis::AsyncCommands;
use sap_audio::io;
use sap_audio::vad::VadDetector;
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
            num_speakers: None,
        };
        producer
            .enqueue(Q_DIARIZE, &diarize_msg)
            .await
            .context("enqueue diarize")?;

        let transcribe_msg = TranscribeMessage {
            job_id: msg.job_id,
            audio_path: msg.audio_path.clone(),
            keyterms: None,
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
    let detector = VadDetector::new(audio.sample_rate);
    let segments = detector.detect_speech(&audio);

    // 3. Write segment WAV files
    let seg_dir = format!("{}/{}/segments", shared_volume, job_id_str);
    if !segments.is_empty() {
        std::fs::create_dir_all(&seg_dir).context("create segments dir")?;
    }

    for (n, seg) in segments.iter().enumerate() {
        let start_sample = (seg.start * f64::from(audio.sample_rate)) as usize;
        let end_sample = (seg.end * f64::from(audio.sample_rate)) as usize;
        let seg_path = format!("{}/seg_{}.wav", seg_dir, n);
        io::write_segment(&seg_path, &audio, start_sample, end_sample)
            .map_err(|e| anyhow::anyhow!("write segment: {e}"))?;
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

    // 5. Fan-out to downstream queues
    let diarize_msg = DiarizeMessage {
        job_id: msg.job_id,
        audio_path: msg.audio_path.clone(),
        num_speakers: None,
    };
    producer
        .enqueue(Q_DIARIZE, &diarize_msg)
        .await
        .context("enqueue diarize")?;

    let transcribe_msg = TranscribeMessage {
        job_id: msg.job_id,
        audio_path: msg.audio_path.clone(),
        keyterms: None,
    };
    producer
        .enqueue(Q_TRANSCRIBE_PRIMARY, &transcribe_msg)
        .await
        .context("enqueue transcribe-primary")?;

    Ok(())
}
