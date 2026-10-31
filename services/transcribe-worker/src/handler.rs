//! Transcribe handler — primary ASR transcription with fan-in gate logic.

use std::time::Instant;

use anyhow::Result;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use sap_core::types::KeytermEntry;
use sap_model::asr_primary::AsrPrimaryClient;
use sap_queue::messages::TranscribeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;
use tracing::{Instrument, error, info, warn};

/// A segment that was successfully transcribed, retained for the aggregate result.
struct SuccessfulSegment {
    segment_id: usize,
    text: String,
    language: String,
    avg_confidence: f64,
}

/// Process a transcribe message: transcribe every preprocessed segment via the
/// primary ASR client, store per-segment results and the aggregate result in the
/// job hash, then perform fan-in with the diarize stage.
///
/// Idempotency: if `transcribe_done` is already set, transcription is skipped.
/// The fan-in gate is still called so that exactly-once semantics are preserved
/// on redelivery ([`FanInGate`] uses `HSETNX` internally).
///
/// # Errors
///
/// Returns an error only on Redis failure. Per-segment ASR or audio-read
/// failures are recorded in the job hash and do not fail the whole job.
pub async fn process(
    mut msg: TranscribeMessage,
    client: &dyn AsrPrimaryClient,
    conn: &mut ConnectionManager,
    shared_volume: &str,
) -> Result<()> {
    let job_key = format!("job:{}", msg.job_id);
    let job_id_str = msg.job_id.to_string();
    let stage_start = Instant::now();

    let done: Option<String> = conn.hget(&job_key, "transcribe_done").await?;
    if done.as_deref() == Some("1") {
        info!(job_id = %job_id_str, "transcribe already done, skipping transcription");
        FanInGate::new(conn.clone())
            .check_and_enqueue(
                &job_id_str,
                "transcribe",
                &msg.usage_context,
                &msg.usage,
                &["diarize", "transcribe"],
                Q_ALIGN_MERGE,
            )
            .await?;
        return Ok(());
    }

    let span = sap_otel::span("transcribe", &job_id_str, &msg.usage_context);
    let work = async {
        // Number of preprocessed speech segments (0 when preprocess found none).
        let segment_count_raw: Option<String> = conn.hget(&job_key, "segment_count").await?;
        let segment_count: usize = segment_count_raw.and_then(|v| v.parse().ok()).unwrap_or(0);

        let mut successes: Vec<SuccessfulSegment> = Vec::new();
        let keyterms_opt = expand_keyterms(msg.keyterms.as_deref());
        let prompt = msg.prompt.clone();

        for n in 0..segment_count {
            let seg_path = format!("{shared_volume}/{job_id_str}/segments/seg_{n}.wav");
            let audio_bytes = match std::fs::read(&seg_path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    error!(job_id = %job_id_str, segment = n, %err, "failed to read segment audio");
                    store_segment_error(conn, &job_key, n, &err.to_string()).await?;
                    continue;
                }
            };

            let seg_start = Instant::now();
            match client
                .transcribe(&audio_bytes, keyterms_opt.as_deref(), prompt.as_deref())
                .await
            {
                Ok(result) => {
                    let seg_elapsed = seg_start.elapsed();
                    if let Some(u) = &result.usage {
                        msg.usage.record_llm(
                            "qwen3-asr",
                            "",
                            u.input_tokens,
                            u.input_cached_tokens,
                            u.output_tokens,
                            seg_elapsed,
                        );
                        sap_otel::usage_meter().record_llm(
                            &job_id_str,
                            &msg.usage_context,
                            u.input_tokens,
                            u.input_cached_tokens,
                            u.output_tokens,
                            seg_elapsed,
                        );
                    }

                    let tokens_json = serde_json::to_string(&result.tokens)?;

                    redis::cmd("HSET")
                        .arg(&job_key)
                        .arg(format!("segment:{n}:text"))
                        .arg(&result.text)
                        .arg(format!("segment:{n}:language"))
                        .arg(&result.language)
                        .arg(format!("segment:{n}:avg_confidence"))
                        .arg(result.confidence)
                        .arg(format!("segment:{n}:tokens"))
                        .arg(&tokens_json)
                        .query_async::<_, ()>(conn)
                        .await?;

                    successes.push(SuccessfulSegment {
                        segment_id: n,
                        text: result.text,
                        language: result.language,
                        avg_confidence: result.confidence,
                    });
                }
                Err(err) => {
                    error!(job_id = %job_id_str, segment = n, %err, "segment transcription failed");
                    store_segment_error(conn, &job_key, n, &err).await?;
                }
            }
        }

        // Aggregate result across successfully transcribed segments, in segment order.
        let mut languages: Vec<String> = Vec::with_capacity(successes.len());
        let mut segments_json = Vec::with_capacity(successes.len());
        for seg in successes {
            languages.push(seg.language.clone());

            let start =
                read_f64_field(conn, &job_key, &format!("segment:{}:start", seg.segment_id))
                    .await?;
            let end =
                read_f64_field(conn, &job_key, &format!("segment:{}:end", seg.segment_id)).await?;

            segments_json.push(serde_json::json!({
                "segment_id": seg.segment_id,
                "start": start,
                "end": end,
                "text": seg.text,
                "language": seg.language,
                "avg_confidence": seg.avg_confidence,
            }));
        }

        let aggregate = serde_json::json!({
            "segments": segments_json,
            "dominant_language": dominant_language(&languages),
        });

        redis::cmd("HSET")
            .arg(&job_key)
            .arg("transcription_result")
            .arg(serde_json::to_string(&aggregate)?)
            .query_async::<_, ()>(conn)
            .await?;

        // Every segment failed: mark the job failed, but still fan in and mark the
        // stage done so downstream does not stall.
        if segment_count > 0 && segments_json.is_empty() {
            warn!(job_id = %job_id_str, "all segments failed transcription, marking job failed");
            redis::cmd("HSET")
                .arg(&job_key)
                .arg("status")
                .arg("failed")
                .query_async::<_, ()>(conn)
                .await?;
        }

        FanInGate::new(conn.clone())
            .check_and_enqueue(
                &job_id_str,
                "transcribe",
                &msg.usage_context,
                &msg.usage,
                &["diarize", "transcribe"],
                Q_ALIGN_MERGE,
            )
            .await?;

        redis::cmd("HSETNX")
            .arg(&job_key)
            .arg("transcribe_done")
            .arg("1")
            .query_async::<_, u32>(conn)
            .await?;

        Ok::<(), anyhow::Error>(())
    };
    work.instrument(span).await?;

    let total_elapsed = stage_start.elapsed();
    msg.usage.record_stage("transcribe", total_elapsed);
    sap_otel::usage_meter().record_stage(
        &job_id_str,
        &msg.usage_context,
        "transcribe",
        total_elapsed,
    );

    Ok(())
}

/// Expand [`KeytermEntry`]s into the flat biasing string list sent to
/// asr-primary.
///
/// Every spelling in an entry acts as a biasing input: plain strings map 1:1,
/// groups contribute all of their `keys`. The entry's canonical spelling (the
/// longest variant) is the primary output form and is always included first.
/// Duplicates across entries are dropped while preserving first-seen order.
/// `None` or a fully empty expansion yields `None` so the model call carries
/// no keyterms item.
#[must_use]
fn expand_keyterms(entries: Option<&[KeytermEntry]>) -> Option<Vec<String>> {
    let entries = entries?;
    if entries.is_empty() {
        return None;
    }
    let mut flat: Vec<String> = Vec::new();
    for entry in entries {
        let canonical = entry.canonical();
        if !canonical.is_empty() && !flat.contains(&canonical) {
            flat.push(canonical);
        }
        for variant in entry.variants() {
            if !variant.is_empty() && !flat.contains(&variant) {
                flat.push(variant);
            }
        }
    }
    if flat.is_empty() { None } else { Some(flat) }
}

/// Store a per-segment error message in the job hash.
async fn store_segment_error(
    conn: &mut ConnectionManager,
    job_key: &str,
    segment: usize,
    message: &str,
) -> Result<()> {
    redis::cmd("HSET")
        .arg(job_key)
        .arg(format!("segment:{segment}:error"))
        .arg(message)
        .query_async::<_, ()>(conn)
        .await?;
    Ok(())
}

/// Pick the most frequent language, breaking ties by first encounter.
///
/// Returns `"en"` when no languages were collected.
#[must_use]
fn dominant_language(languages: &[String]) -> String {
    if languages.is_empty() {
        return "en".to_string();
    }

    let mut tally: Vec<(&str, usize)> = Vec::new();
    for lang in languages {
        match tally.iter_mut().find(|(name, _)| *name == lang.as_str()) {
            Some(entry) => entry.1 += 1,
            None => tally.push((lang.as_str(), 1)),
        }
    }

    let mut best = tally[0];
    for entry in tally.iter().skip(1) {
        if entry.1 > best.1 {
            best = *entry;
        }
    }
    best.0.to_string()
}

/// Read an `f64` value from the job hash, returning `None` when absent or malformed.
async fn read_f64_field(
    conn: &mut ConnectionManager,
    job_key: &str,
    field: &str,
) -> Result<Option<f64>> {
    let value: Option<String> = conn.hget(job_key, field).await?;
    Ok(value.and_then(|v| v.parse::<f64>().ok()))
}

#[cfg(test)]
mod tests {
    use super::expand_keyterms;
    use sap_core::types::KeytermEntry;

    #[test]
    fn plain_strings_pass_through_one_to_one() {
        let entries = vec![
            KeytermEntry::Plain("AGI".into()),
            KeytermEntry::Plain("LLM".into()),
        ];
        let expanded = expand_keyterms(Some(&entries)).unwrap();
        assert_eq!(expanded, vec!["AGI".to_string(), "LLM".to_string()]);
    }

    #[test]
    fn group_yields_canonical_first_then_other_variants_without_duplicates() {
        let entries = vec![KeytermEntry::Group {
            keys: vec!["CBT".into(), "cognitive behavioural therapy".into()],
        }];
        let expanded = expand_keyterms(Some(&entries)).unwrap();
        assert_eq!(
            expanded,
            vec![
                "cognitive behavioural therapy".to_string(),
                "CBT".to_string(),
            ]
        );
    }

    #[test]
    fn canonical_appears_once_when_variants_already_include_it() {
        let entries = vec![KeytermEntry::Group {
            keys: vec!["cognitive behavioural therapy".into(), "CBT".into()],
        }];
        let expanded = expand_keyterms(Some(&entries)).unwrap();
        assert_eq!(
            expanded,
            vec![
                "cognitive behavioural therapy".to_string(),
                "CBT".to_string(),
            ]
        );
        assert_eq!(
            expanded
                .iter()
                .filter(|s| s.as_str() == "cognitive behavioural therapy")
                .count(),
            1
        );
    }

    #[test]
    fn duplicates_across_entries_are_dropped() {
        let entries = vec![
            KeytermEntry::Plain("AGI".into()),
            KeytermEntry::Group {
                keys: vec!["AGI".into(), "AGI research".into()],
            },
        ];
        let expanded = expand_keyterms(Some(&entries)).unwrap();
        assert_eq!(
            expanded,
            vec!["AGI".to_string(), "AGI research".to_string()]
        );
    }

    #[test]
    fn empty_group_keys_contributes_nothing() {
        let entries = vec![
            KeytermEntry::Group { keys: vec![] },
            KeytermEntry::Plain("AGI".into()),
        ];
        let expanded = expand_keyterms(Some(&entries)).unwrap();
        assert_eq!(expanded, vec!["AGI".to_string()]);

        let only_empty = vec![KeytermEntry::Group { keys: vec![] }];
        assert_eq!(expand_keyterms(Some(&only_empty)), None);
    }

    #[test]
    fn none_or_empty_slice_yields_none() {
        assert_eq!(expand_keyterms(None), None);
        assert_eq!(expand_keyterms(Some(&[])), None);
    }
}
