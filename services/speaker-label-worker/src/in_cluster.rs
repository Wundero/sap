//! In-cluster speaker labeling against pgvector enrollments.

use anyhow::Context;
use sqlx::PgPool;
use uuid::Uuid;

use sap_core::enrollment::{EnrolledSpeaker, SpeakerSample};

use crate::embedding::{EmbeddingExtractor, decode_wav_bytes};

/// Enroll a speaker and store a reference sample embedding in pgvector.
///
/// Optionally stores an ordered list of candidate names (`candidate_names`)
/// used for in-transcript name replacement; pass an empty slice to skip.
///
/// # Errors
///
/// Returns an error when the audio cannot be decoded, embedding extraction
/// fails, or the insert fails (including a duplicate `user_id`).
pub async fn enroll_speaker(
    pool: &PgPool,
    extractor: &dyn EmbeddingExtractor,
    user_id: &str,
    display_name: &str,
    candidate_names: &[String],
    audio_bytes: &[u8],
    audio_path: &str,
) -> anyhow::Result<Uuid> {
    let (samples, sample_rate) = decode_wav_bytes(audio_bytes)?;
    let embedding = extractor.extract(&samples, sample_rate).await?;

    let speaker_id: Uuid = sqlx::query_scalar(
        "INSERT INTO speaker_enrollments (user_id, display_name) \
         VALUES ($1, $2) RETURNING speaker_id",
    )
    .bind(user_id)
    .bind(display_name)
    .fetch_one(pool)
    .await
    .context("insert speaker enrollment")?;

    insert_candidate_names(pool, speaker_id, candidate_names).await?;
    insert_sample(pool, speaker_id, &embedding, audio_path, 1.0).await?;
    Ok(speaker_id)
}

/// Insert the ordered candidate names for `speaker_id` (0-based position).
async fn insert_candidate_names(
    pool: &PgPool,
    speaker_id: Uuid,
    candidate_names: &[String],
) -> anyhow::Result<()> {
    if candidate_names.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO speaker_candidate_names (speaker_id, name, position) \
         SELECT $1, name, ord - 1 \
         FROM unnest($2::text[]) WITH ORDINALITY AS t(name, ord)",
    )
    .bind(speaker_id)
    .bind(candidate_names.to_vec())
    .execute(pool)
    .await
    .context("insert speaker candidate names")?;
    Ok(())
}

/// Insert a single reference sample embedding for `speaker_id`.
pub async fn insert_sample(
    pool: &PgPool,
    speaker_id: Uuid,
    embedding: &[f32],
    audio_path: &str,
    confidence: f64,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO speaker_samples (speaker_id, embedding, audio_path, confidence) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(speaker_id)
    .bind(pgvector::Vector::from(embedding.to_vec()))
    .bind(audio_path)
    .bind(confidence)
    .execute(pool)
    .await
    .context("insert speaker sample")?;
    Ok(())
}

/// Apply a self-updating enrollment message: gate on the confidence floor,
/// extract a fresh embedding from the segment audio, insert a sample, and
/// evict past the cap (oldest first, lowest-confidence on age ties).
///
/// # Errors
///
/// Returns an error on audio read, embedding extraction, or database failure.
pub async fn apply_enrollment_update(
    pool: &PgPool,
    extractor: &dyn EmbeddingExtractor,
    floor: f64,
    cap: u32,
    speaker_id: Uuid,
    segment_audio_path: &str,
    confidence: f64,
) -> anyhow::Result<()> {
    if confidence < floor {
        return Ok(());
    }

    let audio = sap_audio::io::read_audio(segment_audio_path)
        .map_err(|e| anyhow::anyhow!("read segment audio {segment_audio_path}: {e}"))?;
    let embedding = extractor.extract(&audio.samples, audio.sample_rate).await?;

    insert_sample(pool, speaker_id, &embedding, segment_audio_path, confidence).await?;
    enforce_sample_cap(pool, speaker_id, cap).await?;
    Ok(())
}

/// Evict the oldest (lowest-confidence on tie) samples so the speaker has at
/// most `cap` samples.
async fn enforce_sample_cap(pool: &PgPool, speaker_id: Uuid, cap: u32) -> anyhow::Result<()> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM speaker_samples WHERE speaker_id = $1")
            .bind(speaker_id)
            .fetch_one(pool)
            .await
            .context("count speaker samples")?;

    if count <= i64::from(cap) {
        return Ok(());
    }

    let excess = count - i64::from(cap);
    let evict: Vec<Uuid> = sqlx::query_scalar(
        "SELECT sample_id FROM speaker_samples WHERE speaker_id = $1 \
         ORDER BY created_at ASC, confidence ASC, sample_id ASC LIMIT $2",
    )
    .bind(speaker_id)
    .bind(excess)
    .fetch_all(pool)
    .await
    .context("select samples to evict")?;

    sqlx::query("DELETE FROM speaker_samples WHERE sample_id = ANY($1)")
        .bind(&evict)
        .execute(pool)
        .await
        .context("delete evicted samples")?;

    Ok(())
}

///
/// # Errors
///
/// Returns an error when any speaker id fails to parse as a UUID or the
/// queries fail.
pub async fn get_speaker_candidates(
    pool: &PgPool,
    speaker_ids: &[Uuid],
) -> anyhow::Result<Vec<EnrolledSpeaker>> {
    if speaker_ids.is_empty() {
        return Ok(Vec::new());
    }

    let speaker_rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT speaker_id, user_id, display_name FROM speaker_enrollments \
         WHERE speaker_id = ANY($1)",
    )
    .bind(speaker_ids)
    .fetch_all(pool)
    .await
    .context("fetch enrolled speakers")?;

    let mut out = Vec::with_capacity(speaker_rows.len());
    for (speaker_id, user_id, display_name) in speaker_rows {
        let sample_rows: Vec<(Uuid, pgvector::Vector, String, Option<f64>)> = sqlx::query_as(
            "SELECT sample_id, embedding, audio_path, confidence FROM speaker_samples \
             WHERE speaker_id = $1 ORDER BY created_at ASC",
        )
        .bind(speaker_id)
        .fetch_all(pool)
        .await
        .context("fetch speaker samples")?;

        let samples = sample_rows
            .into_iter()
            .map(
                |(sample_id, embedding, audio_path, confidence)| SpeakerSample {
                    sample_id,
                    embedding: embedding.to_vec(),
                    audio_path,
                    confidence: confidence.unwrap_or(0.0),
                },
            )
            .collect();

        let candidate_names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM speaker_candidate_names WHERE speaker_id = $1 \
             ORDER BY position ASC",
        )
        .bind(speaker_id)
        .fetch_all(pool)
        .await
        .context("fetch speaker candidate names")?;

        out.push(EnrolledSpeaker {
            speaker_id,
            user_id,
            display_name: display_name.unwrap_or_default(),
            candidate_names,
            samples,
        });
    }

    Ok(out)
}
