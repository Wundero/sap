use std::sync::Arc;

use sap_processing::{
    ChunkedTranscriber, Embedder, HttpDiarizer, HttpEmbedder, ModelCompliance,
    MultiModelTranscriber, PrimaryHttpTranscriber, ProcessingPipeline, SecondaryHttpTranscriber,
    TertiaryHttpTranscriber, Transcriber,
};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::auth::AuthService;
use sap_server::config::Config;
use sap_server::retention;
use sap_server::shutdown::{Shutdown, wait_for_drain};
use sap_server::tts::TtsService;
use sap_server::{audit, webhooks as webhook, worker};
use sap_store::{AuditQuery, Store};

fn init_tracing(filter: Option<&str>, format: Option<&str>) {
    let filter = filter
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_LOG_FILTER").ok())
        .or_else(|| std::env::var("RUST_LOG").ok())
        .unwrap_or_else(|| "info".to_owned());
    let filter = tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|error| {
        eprintln!("invalid log filter: {error}");
        tracing_subscriber::EnvFilter::new("info")
    });
    let format = format
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_LOG_FORMAT").ok())
        .unwrap_or_else(|| "text".to_owned());
    if format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

async fn run_audit_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let store = Store::connect(&database_url).await?;
    match args.first().map(String::as_str) {
        Some("verify") => {
            let verification = store.verify_model_audit_chain().await?;
            if let Some(broken) = verification.broken {
                eprintln!(
                    "audit chain broken at seq {} (record {}): {} (expected {}, actual {})",
                    broken.seq,
                    broken
                        .record_id
                        .map_or_else(|| "unknown".to_owned(), |id| id.to_string()),
                    broken.reason,
                    broken.expected.as_deref().unwrap_or("none"),
                    broken.actual.as_deref().unwrap_or("none"),
                );
                return Err("audit chain verification failed".into());
            }
            println!(
                "verified {} model audit records (head {})",
                verification.records,
                verification.head_hash.as_deref().unwrap_or("none")
            );
            Ok(())
        }
        Some("query") => {
            let mut query = AuditQuery {
                limit: 100,
                ..AuditQuery::default()
            };
            let mut index = 1;
            while index < args.len() {
                let flag = args[index].as_str();
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing value for {flag}"))?;
                match flag {
                    "--session" => {
                        query.session_id = Some(sap_domain::SessionId(value.parse()?));
                    }
                    "--model" => query.model_id = Some(value.clone()),
                    "--checksum" => query.model_checksum = Some(value.clone()),
                    "--override" => {
                        query.compliance_overridden = Some(match value.as_str() {
                            "true" | "1" => true,
                            "false" | "0" => false,
                            _ => return Err(format!("invalid --override value: {value}").into()),
                        });
                    }
                    "--override-reason" => query.override_reason = Some(value.clone()),
                    "--purpose" => query.purpose = Some(value.clone()),
                    "--limit" => query.limit = value.parse()?,
                    other => return Err(format!("unknown audit query option: {other}").into()),
                }
                index += 2;
            }
            let records = store.search_model_audit(None, &query).await?;
            let output = serde_json::json!({
                "records": records.iter().map(sap_store::ModelAuditRecord::to_json).collect::<Vec<_>>()
            });
            println!("{}", serde_json::to_string_pretty(&output)?);
            Ok(())
        }
        _ => Err("usage: sap audit verify | sap audit query [--session UUID] [--model ID] [--checksum SHA256] [--override true|false] [--override-reason TEXT] [--purpose STAGE] [--limit N]".into()),
    }
}

async fn shutdown_signal() -> std::io::Result<()> {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await?;
        Ok::<(), std::io::Error>(())
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
            .recv()
            .await;
        Ok::<(), std::io::Error>(())
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<std::io::Result<()>>();
    tokio::select! {
        result = ctrl_c => result,
        result = terminate => result,
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("bootstrap-sysadmin") {
        init_tracing(None, None);
        if std::env::var("SAP_BOOTSTRAP_CONFIRM").as_deref() != Ok("1") {
            return Err("set SAP_BOOTSTRAP_CONFIRM=1 to create a sysadmin key".into());
        }
        let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
        let store = Store::connect(&database_url).await?;
        let secret = sap_server::admin::bootstrap_sysadmin(&store).await?;
        println!("{secret}");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("audit") {
        init_tracing(Some("warn"), None);
        let args: Vec<String> = std::env::args().skip(2).collect();
        run_audit_command(&args).await?;
        return Ok(());
    }
    let config = Config::load()?;
    init_tracing(config.log_filter.as_deref(), Some(&config.log_format));
    let shutdown = Shutdown::new();
    let internal_token = std::env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let store = Store::connect(&config.database_url).await?;
    if !config.audit.sinks.is_empty() {
        let outbox_store = store.clone();
        let sinks = config.audit.sinks.clone();
        tokio::spawn(async move {
            audit::run_audit_outbox_worker(outbox_store, sinks).await;
        });
    }
    if config.audit.retention_seconds > 0 {
        let retention_store = store.clone();
        let retention_seconds = config.audit.retention_seconds;
        tokio::spawn(async move {
            audit::run_audit_retention(retention_store, retention_seconds).await;
        });
    }
    let quota_store = store.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(error) = quota_store.reap_expired_quotas().await {
                tracing::warn!(%error, "quota reconciliation failed");
            }
        }
    });
    let cleanup_store = store.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(error) = cleanup_store.prune_expired_idempotency().await {
                tracing::warn!(%error, "idempotency cleanup failed");
            }
            if let Err(error) = cleanup_store
                .prune_webhook_history(std::time::Duration::from_secs(7 * 24 * 60 * 60))
                .await
            {
                tracing::warn!(%error, "webhook history cleanup failed");
            }
        }
    });
    let auth = AuthService::new(store.clone(), config.auth_mode);
    let auth = match config.oidc.clone() {
        Some(config) => auth.with_oidc(config),
        None => auth,
    };
    auth.ensure_local_owner().await?;
    if config.auth_mode == sap_server::auth::AuthMode::Disabled {
        store
            .allow_destination(
                sap_server::auth::LOCAL_APP_ID,
                config.audio_stores.default_name(),
            )
            .await?;
    }

    let embedder: Option<Arc<dyn Embedder>> = config.embedding_url.clone().map(|url| {
        let client = HttpEmbedder::new(url);
        let client = match &internal_token {
            Some(token) => client.with_token(token),
            None => client,
        };
        Arc::new(client) as Arc<dyn Embedder>
    });
    let model_runtime = match config.model_pipeline.clone() {
        Some(model_config) => Some(Arc::new(
            sap_server::model_pipeline::ModelPipelineRuntime::load(
                model_config,
                internal_token.clone(),
                config.compliance,
            )
            .await
            .map_err(|error| format!("model pipeline: {error}"))?,
        )),
        None => None,
    };
    let live_transcriber: Option<Arc<dyn Transcriber>> = if model_runtime.is_some() {
        None
    } else {
        config
            .asr_url
            .clone()
            .map(|url| {
                let client = SecondaryHttpTranscriber::new(url);
                let client = match &internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                Arc::new(client) as Arc<dyn Transcriber>
            })
            .or_else(|| {
                config.asr_primary_url.clone().map(|url| {
                    let client = PrimaryHttpTranscriber::new(url);
                    let client = match &internal_token {
                        Some(token) => client.with_token(token),
                        None => client,
                    };
                    Arc::new(client) as Arc<dyn Transcriber>
                })
            })
            .or_else(|| {
                config.asr_tertiary_url.clone().map(|url| {
                    let client = TertiaryHttpTranscriber::new(url);
                    let client = match &internal_token {
                        Some(token) => client.with_token(token),
                        None => client,
                    };
                    Arc::new(client) as Arc<dyn Transcriber>
                })
            })
    };
    let tts = (config.tts_primary_url.is_some() || config.tts_fallback_url.is_some()).then(|| {
        Arc::new(
            TtsService::new(
                config.tts_primary_url.clone(),
                config.tts_fallback_url.clone(),
                config.tts_default_voice.clone(),
            )
            .with_internal_token(internal_token.clone()),
        )
    });

    let acoustic_wake: Option<Arc<dyn sap_wake::AcousticWakeBackend>> =
        match config.wake_backend.as_str() {
            "text" => None,
            "acoustic" => {
                #[cfg(feature = "acoustic-wake")]
                {
                    let path = config
                        .wake_model_path
                        .clone()
                        .ok_or("SAP_WAKE_MODEL_PATH is required for acoustic wake")?;
                    Some(Arc::new(sap_wake::SherpaWakeBackend::new(path)))
                }
                #[cfg(not(feature = "acoustic-wake"))]
                {
                    return Err("server was built without the acoustic-wake feature".into());
                }
            }
            other => return Err(format!("unknown wake backend: {other}").into()),
        };
    let agent = config.llm_url.clone().map(|url| {
        Arc::new(
            AgentService::new(
                url,
                config.llm_model.clone(),
                config.llm_api_key.clone(),
                config.llm_system_prompt.clone(),
            )
            .with_internal_token(internal_token.clone()),
        )
    });
    if let Some(sender) = tts.as_ref().map(|service| service.cancel_sender()) {
        let database_url = config.database_url.clone();
        tokio::spawn(async move {
            sap_server::tts::listen_cancellations(database_url, sender).await;
        });
    }
    let runtime_compliance = sap_server::compliance::RuntimeCompliance {
        settings: config.compliance,
        legacy_asr: live_transcriber
            .is_some()
            .then(ModelCompliance::unknown_remote),
        embedder: embedder.is_some().then(ModelCompliance::unknown_remote),
        rescorer: None,
        shadow_models: Vec::new(),
    };
    let mut drain_tasks = tokio::task::JoinSet::new();
    if config.api {
        let models = sap_server::models::ModelStore::from_env().map(Arc::new);
        let state = api::AppState {
            store: store.clone(),
            auth: auth.clone(),
            audio_stores: config.audio_stores.clone(),
            embedder: embedder.clone(),
            live_transcriber: live_transcriber.clone(),
            pipeline: model_runtime.clone(),
            tts: tts.clone(),
            agent: agent.clone(),
            acoustic_wake: acoustic_wake.clone(),
            models,
            compliance: runtime_compliance,
            audit: config.audit.clone(),
            shutdown: shutdown.clone(),
        };
        let bind = config.bind;
        let app = api::router(state);
        let mut api_drain = shutdown.subscribe();
        drain_tasks.spawn(async move {
            let listener = tokio::net::TcpListener::bind(bind)
                .await
                .expect("bind API listener");
            tracing::info!(%bind, "API listening");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                wait_for_drain(&mut api_drain).await;
            })
            .await
            .expect("API server failed");
        });
    }

    if config.worker {
        let worker_key = std::env::var("SAP_WORKER_KEY")
            .map_err(|_| "SAP_WORKER_KEY is required for the worker role")?;
        if !store
            .verify_worker_key(&sap_server::auth::hash_credential(&worker_key))
            .await?
        {
            return Err("SAP_WORKER_KEY is not an active worker credential".into());
        }
        let transcriber: Arc<dyn Transcriber> = if let Some(runtime) = model_runtime.clone() {
            Arc::new(sap_server::model_pipeline::DynamicTranscriber::new(runtime))
        } else {
            let mut models: Vec<(Box<dyn Transcriber>, f32)> = Vec::new();
            if let Some(url) = config.asr_primary_url.clone() {
                let client = PrimaryHttpTranscriber::new(url);
                let client = match &internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                models.push((Box::new(client), config.asr_primary_weight));
            }
            if let Some(url) = config.asr_tertiary_url.clone() {
                let client = TertiaryHttpTranscriber::new(url);
                let client = match &internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                models.push((Box::new(client), config.asr_tertiary_weight));
            }
            if let Some(url) = config.asr_url.clone() {
                let client = SecondaryHttpTranscriber::new(url);
                let client = match &internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                models.push((Box::new(client), config.asr_secondary_weight));
            }
            let base: Box<dyn Transcriber> = if models.len() == 1 {
                models.remove(0).0
            } else {
                Box::new(MultiModelTranscriber::new(models))
            };
            let chunked: Box<dyn Transcriber> =
                Box::new(ChunkedTranscriber::new(base, config.asr_window_ms));
            match config.diarization_url.clone() {
                Some(diarization_url) => Arc::new(ProcessingPipeline::new(
                    chunked,
                    Some(Box::new({
                        let client = HttpDiarizer::new(diarization_url);
                        match &internal_token {
                            Some(token) => client.with_token(token),
                            None => client,
                        }
                    })),
                )),
                None => Arc::from(chunked),
            }
        };
        let webhook_store = store.clone();
        let webhook_shutdown = shutdown.clone();
        drain_tasks.spawn(async move {
            webhook::run_worker(webhook_store, webhook_shutdown).await;
        });
        let worker_compliance_profile = if model_runtime.is_some() {
            None
        } else {
            live_transcriber
                .is_some()
                .then(ModelCompliance::unknown_remote)
        };
        let embedder_compliance = embedder.is_some().then(ModelCompliance::unknown_remote);
        let default_requirements = config.compliance.default_requirements();
        let audit_sinks = config.audit.sink_names();
        let model_runtime_for_worker = model_runtime.clone();
        for index in 0..config.worker_concurrency {
            let store = store.clone();
            let audio_stores = config.audio_stores.clone();
            let transcriber = transcriber.clone();
            let embedder = embedder.clone();
            let worker_id = format!("{}-{index}", config.worker_id);
            let queues = config.worker_queues.clone();
            let worker_shutdown = shutdown.clone();
            let assembly_store = store.clone();
            let assembly_destinations = audio_stores.clone();
            let worker_runtime = model_runtime_for_worker.clone();
            let worker_sinks = audit_sinks.clone();
            drain_tasks.spawn(async move {
                worker::run(
                    store,
                    audio_stores,
                    transcriber,
                    embedder,
                    queues,
                    worker_id,
                    worker_compliance_profile,
                    embedder_compliance,
                    default_requirements,
                    worker_runtime,
                    worker_sinks,
                    worker_shutdown,
                )
                .await;
            });
            let assembly_queues = config.worker_queues.clone();
            let assembly_shutdown = shutdown.clone();
            drain_tasks.spawn(async move {
                worker::run_session_assembly(
                    assembly_store,
                    assembly_destinations,
                    assembly_queues,
                    format!("assembly-{index}"),
                    assembly_shutdown,
                )
                .await;
            });
        }
    }

    if config.retention_seconds > 0 {
        let store = store.clone();
        let audio_stores = config.audio_stores.clone();
        let retention = std::time::Duration::from_secs(config.retention_seconds);
        tokio::spawn(async move {
            retention::run(store, audio_stores, retention).await;
        });
    }

    shutdown_signal().await?;
    let grace = config.shutdown_timeout;
    let deadline = shutdown.begin(grace);
    tracing::info!(?grace, "shutdown signal received; draining");
    let hard_deadline = deadline + std::time::Duration::from_secs(5);
    while !drain_tasks.is_empty() {
        tokio::select! {
            result = drain_tasks.join_next() => {
                if let Some(Err(error)) = result
                    && !error.is_cancelled()
                {
                    tracing::error!(%error, "shutdown task failed");
                }
            }
            () = tokio::time::sleep_until(hard_deadline) => {
                tracing::warn!(
                    remaining = drain_tasks.len(),
                    "shutdown deadline reached; aborting remaining tasks"
                );
                drain_tasks.abort_all();
                break;
            }
        }
    }
    Ok(())
}
