use std::sync::Arc;
use std::time::{Duration, Instant};

use redis::aio::ConnectionManager;
use sap_core::types::{SpeakerSource, TranscriptionRequest};
use sap_core::usage::UsageContext;
use sap_queue::messages::{EnrollmentUpdateMessage, SpeakerLabelMessage};
use sap_queue::streams::{Q_ENROLLMENT_UPDATE, Q_SPEAKER_LABEL};
use sap_redis::consumer::StreamConsumer;
use speaker_label_worker::embedding::EmbeddingExtractor;
use speaker_label_worker::handler::{SpeakerLabelConfig, SpeakerLabelDeps, handle};
use speaker_label_worker::in_cluster;
use tracing::{Instrument, info, warn};

struct WorkerConfig {
    redis_url: String,
    postgres_url: Option<String>,
    shared_volume: String,
    similarity_threshold: f64,
    enrollment_confidence_floor: f64,
    enrollment_sample_cap: u32,
    external_api_default_cache_ttl: u64,
    #[cfg_attr(not(feature = "sherpa"), allow(dead_code))]
    embedding_model_path: String,
}

impl WorkerConfig {
    fn from_env() -> Self {
        fn var(key: &str, default: &str) -> String {
            std::env::var(key).unwrap_or_else(|_| default.to_string())
        }
        fn var_opt(key: &str) -> Option<f64> {
            std::env::var(key).ok().and_then(|s| s.parse().ok())
        }
        Self {
            redis_url: var("REDIS_URL", "redis://127.0.0.1:6379"),
            postgres_url: std::env::var("POSTGRES_URL").ok().filter(|s| !s.is_empty()),
            shared_volume: var("SHARED_VOLUME_PATH", "/tmp/sap-audio"),
            similarity_threshold: var_opt("SIMILARITY_THRESHOLD").unwrap_or(0.7),
            enrollment_confidence_floor: var_opt("ENROLLMENT_CONFIDENCE_FLOOR").unwrap_or(0.95),
            enrollment_sample_cap: std::env::var("ENROLLMENT_SAMPLE_CAP")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(20),
            external_api_default_cache_ttl: std::env::var("EXTERNAL_API_DEFAULT_CACHE_TTL")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(7200),
            embedding_model_path: var("EMBEDDING_MODEL_PATH", "/models/3dspeaker-embedding"),
        }
    }

    fn handler_config(&self) -> SpeakerLabelConfig {
        SpeakerLabelConfig {
            shared_volume: self.shared_volume.clone(),
            similarity_threshold: self.similarity_threshold,
            enrollment_confidence_floor: self.enrollment_confidence_floor,
            enrollment_sample_cap: self.enrollment_sample_cap,
            external_api_default_cache_ttl: self.external_api_default_cache_ttl,
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _guard = sap_otel::init("speaker-label-worker")?;

    let config = WorkerConfig::from_env();
    let client = redis::Client::open(config.redis_url.as_str())?;
    let conn: ConnectionManager = client.get_connection_manager().await?;

    let embedding: Arc<dyn EmbeddingExtractor> = {
        #[cfg(feature = "sherpa")]
        {
            let model_file = format!("{}/model.onnx", config.embedding_model_path);
            Arc::new(speaker_label_worker::embedding::SherpaEmbeddingExtractor::new(model_file))
        }
        #[cfg(not(feature = "sherpa"))]
        {
            warn!("built without the `sherpa` feature; full-labeling tiers will be unavailable");
            Arc::new(speaker_label_worker::embedding::FailingEmbeddingExtractor)
        }
    };
    let pool = match &config.postgres_url {
        Some(url) => Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(5)
                .connect(url)
                .await?,
        ),
        None => None,
    };
    let deps = Arc::new(SpeakerLabelDeps {
        embedding,
        pool,
        config: config.handler_config(),
    });

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9106);
    let health_app = axum::Router::new().route(
        "/health",
        axum::routing::get(|| async { axum::http::StatusCode::OK }),
    );
    let health_listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{health_port}"))
        .await
        .expect("bind health port");
    tokio::spawn(async move {
        axum::serve(health_listener, health_app).await.ok();
    });
    info!(%health_port, "health endpoint started");

    tokio::try_join!(
        speaker_label_loop(conn.clone(), deps.clone()),
        enrollment_update_loop(conn.clone(), deps.clone()),
    )?;
    Ok(())
}

async fn speaker_label_loop(
    conn: ConnectionManager,
    deps: Arc<SpeakerLabelDeps>,
) -> anyhow::Result<()> {
    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_SPEAKER_LABEL,
        "speaker-label",
        "speaker-label-1",
    )
    .await?;
    claim_and_process_pending(&mut consumer, conn.clone(), deps.as_ref()).await;

    info!(stream = Q_SPEAKER_LABEL, "speaker-label-worker consuming");
    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for stream_key in &reply.keys {
                    for entry in &stream_key.ids {
                        let entry_id = entry.id.clone();
                        let Some(data) = entry.get::<String>("data") else {
                            warn!(id = %entry_id, "message missing data field");
                            continue;
                        };
                        let msg: SpeakerLabelMessage = match serde_json::from_str(&data) {
                            Ok(msg) => msg,
                            Err(error) => {
                                warn!(id = %entry_id, %error, "dropping malformed message");
                                consumer.ack_message(&entry_id).await?;
                                continue;
                            }
                        };
                        let job_id_str = msg.job_id.to_string();
                        let span = sap_otel::span("speaker_label", &job_id_str, &msg.usage_context);
                        match handle(conn.clone(), msg, deps.as_ref())
                            .instrument(span)
                            .await
                        {
                            Ok(()) => {
                                consumer.ack_message(&entry_id).await?;
                                info!(job_id = %job_id_str, "job forwarded to finalize queue");
                            }
                            Err(error) => {
                                warn!(job_id = %job_id_str, %error, "handler failed; leaving message pending");
                            }
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => warn!(%error, "stream read failed"),
        }
    }
}

async fn enrollment_update_loop(
    conn: ConnectionManager,
    deps: Arc<SpeakerLabelDeps>,
) -> anyhow::Result<()> {
    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_ENROLLMENT_UPDATE,
        "enrollment-update",
        "enrollment-update-1",
    )
    .await?;
    let _ = consumer.claim_pending(Duration::from_secs(30)).await;

    info!(
        stream = Q_ENROLLMENT_UPDATE,
        "enrollment-update consumer running"
    );
    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for stream_key in &reply.keys {
                    for entry in &stream_key.ids {
                        let entry_id = entry.id.clone();
                        let Some(data) = entry.get::<String>("data") else {
                            warn!(id = %entry_id, "message missing data field");
                            continue;
                        };
                        let msg: EnrollmentUpdateMessage = match serde_json::from_str(&data) {
                            Ok(msg) => msg,
                            Err(error) => {
                                warn!(id = %entry_id, %error, "dropping malformed enrollment message");
                                consumer.ack_message(&entry_id).await?;
                                continue;
                            }
                        };
                        match process_enrollment_update(&conn, &msg, deps.as_ref()).await {
                            Ok(()) => {
                                consumer.ack_message(&entry_id).await?;
                            }
                            Err(error) => {
                                warn!(job_id = %msg.job_id, %error, "enrollment update failed; leaving message pending");
                            }
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => warn!(%error, "enrollment stream read failed"),
        }
    }
}

async fn process_enrollment_update(
    conn: &ConnectionManager,
    msg: &EnrollmentUpdateMessage,
    deps: &SpeakerLabelDeps,
) -> anyhow::Result<()> {
    let stage_started = Instant::now();

    let Some(pool) = deps.pool.as_ref() else {
        warn!(job_id = %msg.job_id, "enrollment update received but no postgres pool configured");
        return Ok(());
    };

    let (floor, cap) = enrollment_policy(conn, &msg.job_id.to_string(), &deps.config).await?;
    let result = in_cluster::apply_enrollment_update(
        pool,
        deps.embedding.as_ref(),
        floor,
        cap,
        msg.speaker_id,
        &msg.segment_audio_path,
        msg.confidence,
    )
    .await;

    sap_otel::usage_meter().record_stage(
        &msg.job_id.to_string(),
        &UsageContext::default(),
        "enrollment_update",
        stage_started.elapsed(),
    );

    result
}

async fn enrollment_policy(
    conn: &ConnectionManager,
    job_id: &str,
    config: &SpeakerLabelConfig,
) -> anyhow::Result<(f64, u32)> {
    let job_key = format!("job:{job_id}");
    let request_json: Option<String> = redis::cmd("HGET")
        .arg(&job_key)
        .arg("request_json")
        .query_async(&mut conn.clone())
        .await?;

    let mut floor = config.enrollment_confidence_floor;
    let mut cap = config.enrollment_sample_cap;

    if let Some(json) = request_json
        && let Ok(request) = serde_json::from_str::<TranscriptionRequest>(&json)
        && let Some(SpeakerSource::InCluster {
            enrollment_confidence_floor,
            enrollment_sample_cap,
            ..
        }) = &request.speaker_source
    {
        floor = enrollment_confidence_floor.unwrap_or(floor);
        cap = enrollment_sample_cap.unwrap_or(cap);
    }

    Ok((floor, cap))
}

/// Claim and process messages left pending by a previously crashed instance.
async fn claim_and_process_pending(
    consumer: &mut StreamConsumer,
    conn: ConnectionManager,
    deps: &SpeakerLabelDeps,
) {
    let reply = match consumer.claim_pending(Duration::from_secs(30)).await {
        Ok(reply) => reply,
        Err(error) => {
            warn!(%error, "claim_pending failed, continuing");
            return;
        }
    };

    for entry in &reply.ids {
        let entry_id = entry.id.clone();
        let Some(data) = entry.get::<String>("data") else {
            if let Err(error) = consumer.ack_message(&entry_id).await {
                warn!(id = %entry_id, %error, "ack of claimed message failed");
            }
            continue;
        };
        let msg: SpeakerLabelMessage = match serde_json::from_str(&data) {
            Ok(msg) => msg,
            Err(error) => {
                warn!(id = %entry_id, %error, "claimed message deserialization failed");
                if let Err(error) = consumer.ack_message(&entry_id).await {
                    warn!(id = %entry_id, %error, "ack of claimed message failed");
                }
                continue;
            }
        };
        let job_id_str = msg.job_id.to_string();
        let span = sap_otel::span("speaker_label", &job_id_str, &msg.usage_context);
        match handle(conn.clone(), msg, deps).instrument(span).await {
            Ok(()) => {
                if let Err(error) = consumer.ack_message(&entry_id).await {
                    warn!(id = %entry_id, %error, "ack of claimed message failed");
                }
            }
            Err(error) => {
                warn!(id = %entry_id, job_id = %job_id_str, %error, "processing claimed message failed");
            }
        }
    }
}
