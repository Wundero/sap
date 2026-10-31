//! Speaker-label handler — tier dispatch router.
//!
//! Consumes `q:speaker-label` messages and routes across five paths:
//! passthrough (no `speaker_source`, no `num_speakers`), count-only
//! (`num_speakers` set, no `speaker_source`), in-cluster, external-API, and
//! external-Postgres. The latter three converge on the same centroid +
//! cosine-similarity matching step.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{Segment, SpeakerSource};
use sap_queue::messages::{FinalizeMessage, SpeakerLabelMessage, SpeakerMatchRecord};
use sap_queue::streams::Q_FINALIZE;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::embedding::{EmbeddingExtractor, decode_wav_bytes};
use crate::external_api::{self, UserAudioSnippet};
use crate::external_postgres;
use crate::in_cluster;
use crate::name_replace::{self, ResolvedSpeaker};

/// Service-level configuration for the speaker-label worker.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerLabelConfig {
    /// Shared volume path (holds `{job_id}/original.wav`).
    pub shared_volume: String,
    /// Cosine-similarity threshold above which a cluster is labeled.
    pub similarity_threshold: f64,
    /// Default enrollment confidence floor.
    pub enrollment_confidence_floor: f64,
    /// Default enrollment sample cap.
    pub enrollment_sample_cap: u32,
    /// Fallback TTL for the external-API cache when no `Cache-Control` header.
    pub external_api_default_cache_ttl: u64,
}

impl Default for SpeakerLabelConfig {
    fn default() -> Self {
        Self {
            shared_volume: "/tmp/sap-audio".to_string(),
            similarity_threshold: 0.7,
            enrollment_confidence_floor: 0.95,
            enrollment_sample_cap: 20,
            external_api_default_cache_ttl: 7200,
        }
    }
}

/// Dependencies injected into [`handle`].
pub struct SpeakerLabelDeps {
    /// Embedding extractor shared across all tiers.
    pub embedding: Arc<dyn EmbeddingExtractor>,
    /// Enrollment pool for the in-cluster tier (required only for in-cluster).
    pub pool: Option<sqlx::PgPool>,
    /// Service-level configuration.
    pub config: SpeakerLabelConfig,
}

/// Model name recorded for embedding-extraction calls (snippet batches and
/// cluster-centroid computation). The embedding model path is not carried on
/// [`SpeakerLabelDeps`], so the generic name is used.
const EMBEDDING_MODEL: &str = "embedding";

/// A candidate speaker embedding for matching.
struct Candidate {
    label: String,
    speaker_id: Option<Uuid>,
    user_id: Option<String>,
    candidate_names: Vec<String>,
    embedding: Vec<f32>,
}

/// Shared read-only environment threaded through the labeling dispatch.
struct LabelEnv<'a> {
    conn: &'a ConnectionManager,
    job_id: &'a str,
    deps: &'a SpeakerLabelDeps,
}

/// Process a [`SpeakerLabelMessage`].
///
/// Owns the message so accumulated usage (model calls + stage timing) can be
/// recorded and forwarded to the finalize worker verbatim.
///
/// # Errors
///
/// Returns an error when tier dispatch, matching, or Redis persistence fails.
pub async fn handle(
    conn: ConnectionManager,
    mut msg: SpeakerLabelMessage,
    deps: &SpeakerLabelDeps,
) -> anyhow::Result<()> {
    let stage_started = Instant::now();
    let job_id = msg.job_id.to_string();
    let job_key = format!("job:{job_id}");

    let done: Option<String> = conn.clone().hget(&job_key, "speaker_label_done").await?;
    if done.as_deref() == Some("1") {
        info!(job_id = %job_id, "speaker-label already done, forwarding to finalize");
        forward_to_finalize(&conn, &job_key, &msg).await?;
        record_stage(&mut msg, &job_id, stage_started.elapsed());
        return Ok(());
    }

    let mut state = JobState::new(conn.clone());
    let mut segments = state.get_segments(&job_id).await?;

    let env = LabelEnv {
        conn: &conn,
        job_id: &job_id,
        deps,
    };
    let resolved = if msg.channel_speakers.is_some() && segments.iter().any(|s| s.channel.is_some())
    {
        label_by_channel(&mut msg, &mut segments, &env).await?
    } else {
        label_top_level(&mut msg, &mut segments, &env).await?
    };

    if msg.replace_labels_in_transcript {
        name_replace::replace_names_in_transcript(&mut segments, &resolved);
    }

    let json = serde_json::to_string(&segments)?;
    cmd("HSET")
        .arg(&job_key)
        .arg("segments")
        .arg(&json)
        .query_async::<_, i64>(&mut conn.clone())
        .await?;

    forward_to_finalize(&conn, &job_key, &msg).await?;

    cmd("HSETNX")
        .arg(&job_key)
        .arg("speaker_label_done")
        .arg("1")
        .query_async::<_, ()>(&mut conn.clone())
        .await?;

    record_stage(&mut msg, &job_id, stage_started.elapsed());

    Ok(())
}

/// Apply the top-level (single-channel) labeling path.
///
/// The passthrough/count-only tiers clear labels; a configured
/// [`SpeakerSource`] runs its full-labeling tier. `speaker_labels` overrides
/// the matched label for covered user ids. Returns the matched enrolled
/// speakers for in-transcript name replacement (empty outside `in_cluster`).
async fn label_top_level(
    msg: &mut SpeakerLabelMessage,
    segments: &mut [Segment],
    env: &LabelEnv<'_>,
) -> anyhow::Result<Vec<ResolvedSpeaker>> {
    match msg.speaker_source.clone() {
        None => {
            clear_labels(segments, None);
            if msg.num_speakers.is_some() {
                debug!(job_id = %env.job_id, "count-only tier: clusters remain unlabeled");
            } else {
                debug!(job_id = %env.job_id, "passthrough: cleared speaker labels");
            }
            Ok(Vec::new())
        }
        Some(source) => {
            let speaker_labels = msg.speaker_labels.clone();
            let (matches, resolved) =
                dispatch(&source, segments, None, &speaker_labels, env, msg).await?;
            write_speaker_matches(env.conn, env.job_id, &matches).await?;
            Ok(resolved)
        }
    }
}

/// Apply per-channel labeling when `channel_speakers` is present and segments
/// carry a channel.
///
/// Segments are partitioned by channel; each channel resolves its effective
/// config as `channel_speakers[i]` fields when present, else the top-level
/// message fields, else the "none" tier. Segments missing a channel (mixed
/// input) are treated as "none" tier. Returns the matched enrolled speakers
/// across all channels for in-transcript name replacement.
async fn label_by_channel(
    msg: &mut SpeakerLabelMessage,
    segments: &mut [Segment],
    env: &LabelEnv<'_>,
) -> anyhow::Result<Vec<ResolvedSpeaker>> {
    let channels: BTreeSet<i32> = segments.iter().filter_map(|s| s.channel).collect();

    let mut all_matches: Vec<SpeakerMatchRecord> = Vec::new();
    let mut all_resolved: Vec<ResolvedSpeaker> = Vec::new();
    let mut did_full_label = false;

    for channel in channels {
        let channel_cfg = msg
            .channel_speakers
            .as_ref()
            .and_then(|cs| cs.get(channel as usize));
        let eff_source = channel_cfg
            .and_then(|c| c.speaker_source.clone())
            .or_else(|| msg.speaker_source.clone());
        let eff_labels = channel_cfg
            .and_then(|c| c.speaker_labels.clone())
            .or_else(|| msg.speaker_labels.clone());

        match &eff_source {
            None => {
                clear_labels(segments, Some(channel));
                debug!(job_id = %env.job_id, channel, "channel labeling tier: none/count-only");
            }
            Some(source) => {
                did_full_label = true;
                let (matches, resolved) =
                    dispatch(source, segments, Some(channel), &eff_labels, env, msg).await?;
                all_matches.extend(matches);
                all_resolved.extend(resolved);
            }
        }
    }

    for segment in segments.iter_mut() {
        if segment.channel.is_none() {
            segment.speaker.label = None;
            segment.speaker.confidence = None;
        }
    }

    if did_full_label {
        write_speaker_matches(env.conn, env.job_id, &all_matches).await?;
    }

    Ok(all_resolved)
}

/// Route a configured [`SpeakerSource`] to its full-labeling tier, restricted
/// to `channel` (when `Some`). Returns the in-cluster `speaker_matches`
/// records plus the matched enrolled speakers for name replacement (both empty
/// for the external tiers).
async fn dispatch(
    source: &SpeakerSource,
    segments: &mut [Segment],
    channel: Option<i32>,
    speaker_labels: &Option<HashMap<String, String>>,
    env: &LabelEnv<'_>,
    msg: &mut SpeakerLabelMessage,
) -> anyhow::Result<(Vec<SpeakerMatchRecord>, Vec<ResolvedSpeaker>)> {
    match source {
        SpeakerSource::InCluster { ids, .. } => {
            let pool = env.deps.pool.as_ref().ok_or_else(|| {
                anyhow::anyhow!("in_cluster speaker source requires a postgres pool")
            })?;
            let speaker_ids = parse_ids(ids.as_deref().unwrap_or(&[]))?;
            let enrolled = in_cluster::get_speaker_candidates(pool, &speaker_ids).await?;
            let candidates: Vec<Candidate> = enrolled
                .iter()
                .flat_map(|speaker| {
                    speaker.samples.iter().map(|sample| Candidate {
                        label: speaker.display_name.clone(),
                        speaker_id: Some(speaker.speaker_id),
                        user_id: Some(speaker.user_id.clone()),
                        candidate_names: speaker.candidate_names.clone(),
                        embedding: sample.embedding.clone(),
                    })
                })
                .collect();
            label_with_candidates(
                segments,
                channel,
                candidates,
                speaker_labels,
                env,
                msg,
                true,
            )
            .await
        }
        SpeakerSource::ExternalApi {
            user_ids,
            api_base_url,
        } => {
            let base = api_base_url.as_deref().ok_or_else(|| {
                anyhow::anyhow!("external_api speaker source requires api_base_url")
            })?;
            let user_ids = user_ids.clone().unwrap_or_default();
            let mut cache = sap_redis::cache::Cache::new(env.conn.clone());
            let config = external_api::ExternalApiConfig {
                default_cache_ttl_seconds: env.deps.config.external_api_default_cache_ttl,
            };
            let snippets =
                external_api::fetch_user_snippets(base, &user_ids, &mut cache, &config).await?;
            let audio_bytes = snippets.iter().map(|s| s.audio_bytes.len() as u64).sum();
            let started = Instant::now();
            let candidates = embed_snippets(snippets, env.deps.embedding.as_ref()).await?;
            record_embedding_call(msg, env.job_id, 0.0, audio_bytes, started.elapsed());
            label_with_candidates(
                segments,
                channel,
                candidates,
                speaker_labels,
                env,
                msg,
                false,
            )
            .await
        }
        SpeakerSource::ExternalPostgres {
            user_ids,
            postgres_url,
            table_name,
            user_id_column,
            audio_snippet_column,
        } => {
            let url = postgres_url.as_deref().ok_or_else(|| {
                anyhow::anyhow!("external_postgres speaker source requires postgres_url")
            })?;
            let table = table_name.as_deref().ok_or_else(|| {
                anyhow::anyhow!("external_postgres speaker source requires table_name")
            })?;
            let uid_col = user_id_column.as_deref().ok_or_else(|| {
                anyhow::anyhow!("external_postgres speaker source requires user_id_column")
            })?;
            let audio_col = audio_snippet_column.as_deref().ok_or_else(|| {
                anyhow::anyhow!("external_postgres speaker source requires audio_snippet_column")
            })?;
            let user_ids = user_ids.clone().unwrap_or_default();
            let fetched = external_postgres::fetch_snippets_from_external_pg(
                url, table, uid_col, audio_col, &user_ids,
            )
            .await?;
            for failure in &fetched.decode_failures {
                warn!(
                    job_id = %env.job_id,
                    user_id = %failure,
                    "external_postgres snippet failed to decode as audio"
                );
            }
            let audio_bytes = fetched
                .snippets
                .iter()
                .map(|s| s.audio_bytes.len() as u64)
                .sum();
            let started = Instant::now();
            let candidates = embed_snippets(fetched.snippets, env.deps.embedding.as_ref()).await?;
            record_embedding_call(msg, env.job_id, 0.0, audio_bytes, started.elapsed());
            label_with_candidates(
                segments,
                channel,
                candidates,
                speaker_labels,
                env,
                msg,
                false,
            )
            .await
        }
    }
}

/// Compute embeddings for raw snippets, skipping undecodable audio.
async fn embed_snippets(
    snippets: Vec<UserAudioSnippet>,
    extractor: &dyn EmbeddingExtractor,
) -> anyhow::Result<Vec<Candidate>> {
    let mut out = Vec::with_capacity(snippets.len());
    for snippet in snippets {
        let Ok((samples, rate)) = decode_wav_bytes(&snippet.audio_bytes) else {
            warn!(user_id = %snippet.user_id, "skipping undecodable snippet");
            continue;
        };
        let embedding = extractor.extract(&samples, rate).await?;
        out.push(Candidate {
            label: snippet.user_id.clone(),
            speaker_id: None,
            user_id: Some(snippet.user_id),
            candidate_names: Vec::new(),
            embedding,
        });
    }
    Ok(out)
}

/// Shared matching step: compute centroids, match against candidates, and
/// assign labels. For the in-cluster tier, returns `speaker_matches` for the
/// enrollment self-update loop plus the matched enrolled speakers for
/// in-transcript name replacement; both are empty for the external tiers.
async fn label_with_candidates(
    segments: &mut [Segment],
    channel: Option<i32>,
    candidates: Vec<Candidate>,
    speaker_labels: &Option<HashMap<String, String>>,
    env: &LabelEnv<'_>,
    msg: &mut SpeakerLabelMessage,
    in_cluster: bool,
) -> anyhow::Result<(Vec<SpeakerMatchRecord>, Vec<ResolvedSpeaker>)> {
    let audio_path = format!(
        "{}/{}/original.wav",
        env.deps.config.shared_volume, env.job_id
    );
    let started = Instant::now();
    let centroids = crate::label::compute_cluster_centroids(
        segments,
        channel,
        &audio_path,
        env.deps.embedding.as_ref(),
    )
    .await?;
    record_embedding_call(msg, env.job_id, 0.0, 0, started.elapsed());

    let candidate_embeddings: Vec<Vec<f32>> =
        candidates.iter().map(|c| c.embedding.clone()).collect();
    let centroid_vecs: Vec<Vec<f32>> = centroids.iter().map(|c| c.centroid.clone()).collect();
    let matches = sap_core::matching::match_clusters(
        &centroid_vecs,
        &candidate_embeddings,
        env.deps.config.similarity_threshold,
    );

    let mut labels: HashMap<String, (String, Option<Uuid>, f64)> = HashMap::new();
    let mut resolved: Vec<ResolvedSpeaker> = Vec::new();
    let mut resolved_users: HashSet<String> = HashSet::new();
    for (centroid, best) in centroids.iter().zip(&matches) {
        if let Some(best) = best {
            let candidate = &candidates[best.candidate_index];
            let resolved_label = override_label(
                candidate.user_id.as_deref(),
                &candidate.label,
                speaker_labels,
            );
            labels.insert(
                centroid.cluster_id.clone(),
                (resolved_label.clone(), candidate.speaker_id, best.score),
            );
            if in_cluster
                && let Some(user_id) = &candidate.user_id
                && resolved_users.insert(user_id.clone())
            {
                resolved.push(ResolvedSpeaker {
                    user_id: user_id.clone(),
                    resolved_label,
                    candidate_names: candidate.candidate_names.clone(),
                });
            }
        }
    }

    for segment in segments.iter_mut() {
        if channel.is_some() && segment.channel != channel {
            continue;
        }
        match labels.get(&segment.speaker.cluster_id) {
            Some((label, _, confidence)) => {
                segment.speaker.label = Some(label.clone());
                segment.speaker.confidence = Some(*confidence);
            }
            None => {
                segment.speaker.label = None;
                segment.speaker.confidence = None;
            }
        }
    }

    let speaker_matches = if in_cluster {
        build_speaker_matches(
            segments,
            &labels,
            env.job_id,
            &env.deps.config.shared_volume,
        )?
    } else {
        Vec::new()
    };
    Ok((speaker_matches, resolved))
}

/// Apply the `speaker_labels` override (if present) over the resolved label,
/// keyed by the matched speaker's user id.
fn override_label(
    user_id: Option<&str>,
    resolved: &str,
    speaker_labels: &Option<HashMap<String, String>>,
) -> String {
    user_id
        .and_then(|id| speaker_labels.as_ref().and_then(|map| map.get(id)))
        .cloned()
        .unwrap_or_else(|| resolved.to_owned())
}

/// Write the `speaker_matches` field to the job hash.
async fn write_speaker_matches(
    conn: &ConnectionManager,
    job_id: &str,
    speaker_matches: &[SpeakerMatchRecord],
) -> anyhow::Result<()> {
    let matches_json = serde_json::to_string(speaker_matches)?;
    let mut write_conn = conn.clone();
    cmd("HSET")
        .arg(format!("job:{job_id}"))
        .arg("speaker_matches")
        .arg(&matches_json)
        .query_async::<_, i64>(&mut write_conn)
        .await?;
    Ok(())
}

/// Slice and persist per-segment audio for in-cluster matches, producing the
/// records the finalize worker turns into `q:enrollment-update` messages.
fn build_speaker_matches(
    segments: &[Segment],
    labels: &HashMap<String, (String, Option<Uuid>, f64)>,
    job_id: &str,
    shared_volume: &str,
) -> anyhow::Result<Vec<SpeakerMatchRecord>> {
    let audio_path = format!("{shared_volume}/{job_id}/original.wav");
    let audio = sap_audio::io::read_audio(&audio_path)
        .map_err(|e| anyhow::anyhow!("read original audio {audio_path}: {e}"))?;
    let seg_dir = format!("{shared_volume}/{job_id}/segments");
    std::fs::create_dir_all(&seg_dir)?;

    let mut records = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let Some((label, Some(speaker_id), confidence)) = labels.get(&segment.speaker.cluster_id)
        else {
            continue;
        };
        let start =
            ((segment.start * f64::from(audio.sample_rate)) as usize).min(audio.samples.len());
        let end = ((segment.end * f64::from(audio.sample_rate)) as usize).min(audio.samples.len());
        let start = start.min(end);
        let seg_path = format!("{seg_dir}/label_{index}.wav");
        sap_audio::io::write_segment(&seg_path, &audio, start, end)
            .map_err(|e| anyhow::anyhow!("write segment audio: {e}"))?;
        records.push(SpeakerMatchRecord {
            cluster_id: segment.speaker.cluster_id.clone(),
            label: Some(label.clone()),
            confidence: Some(*confidence),
            speaker_id: Some(*speaker_id),
            segment_audio_path: Some(seg_path),
        });
    }
    Ok(records)
}

/// Clear speaker labels and confidence on every segment (passthrough/count-only),
/// optionally restricted to a single channel.
fn clear_labels(segments: &mut [Segment], channel: Option<i32>) {
    for segment in segments {
        if channel.is_some() && segment.channel != channel {
            continue;
        }
        segment.speaker.label = None;
        segment.speaker.confidence = None;
    }
}

/// Parse speaker-id strings into UUIDs.
fn parse_ids(ids: &[String]) -> anyhow::Result<Vec<Uuid>> {
    ids.iter()
        .map(|s| Uuid::parse_str(s).map_err(|e| anyhow::anyhow!("invalid speaker id '{s}': {e}")))
        .collect()
}

/// Forward the job to the finalize queue with its stored webhook URL and the
/// accumulated usage context/accumulator carried on the message.
async fn forward_to_finalize(
    conn: &ConnectionManager,
    job_key: &str,
    msg: &SpeakerLabelMessage,
) -> anyhow::Result<()> {
    let mut producer = StreamProducer::new(conn.clone());
    let webhook_url: Option<String> = cmd("HGET")
        .arg(job_key)
        .arg("webhook_url")
        .query_async(&mut conn.clone())
        .await?;
    producer
        .enqueue(
            Q_FINALIZE,
            &FinalizeMessage {
                job_id: msg.job_id,
                webhook_url,
                usage_context: msg.usage_context.clone(),
                usage: msg.usage.clone(),
            },
        )
        .await?;
    Ok(())
}

/// Record one embedding-extraction model call in both the message accumulator
/// and the process-wide usage meter.
fn record_embedding_call(
    msg: &mut SpeakerLabelMessage,
    job_id: &str,
    audio_seconds: f64,
    audio_bytes: u64,
    elapsed: Duration,
) {
    msg.usage
        .record_model(EMBEDDING_MODEL, "", audio_seconds, audio_bytes, elapsed);
    sap_otel::usage_meter().record_model(
        job_id,
        &msg.usage_context,
        EMBEDDING_MODEL,
        "",
        audio_seconds,
        audio_bytes,
        elapsed,
    );
}

/// Record the `speaker_label` stage duration in both the message accumulator
/// and the process-wide usage meter.
fn record_stage(msg: &mut SpeakerLabelMessage, job_id: &str, elapsed: Duration) {
    msg.usage.record_stage("speaker_label", elapsed);
    sap_otel::usage_meter().record_stage(job_id, &msg.usage_context, "speaker_label", elapsed);
}
