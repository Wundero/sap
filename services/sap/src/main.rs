use std::sync::Arc;
use std::sync::atomic::AtomicU32;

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
use sap_server::tts::TtsService;
use sap_server::{webhooks as webhook, worker};
use sap_store::Store;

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
    let config = Config::load()?;
    init_tracing(config.log_filter.as_deref(), Some(&config.log_format));
    let internal_token = std::env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let store = Store::connect(&config.database_url).await?;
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
        Some(model_config) => match sap_server::model_pipeline::ModelPipelineRuntime::load(
            model_config,
            internal_token.clone(),
            config.compliance,
        )
        .await
        {
            Ok(runtime) => Some(Arc::new(runtime)),
            Err(error) if config.api => {
                tracing::error!(
                    %error,
                    "model pipeline failed to load; API role will stay up without it"
                );
                None
            }
            Err(error) => return Err(format!("model pipeline: {error}").into()),
        },
        None => None,
    };
    let cluster_handle = match config.cluster.as_ref() {
        Some(cluster_config) => {
            let pipeline = match &model_runtime {
                Some(runtime) => Some(runtime.current().await.bindings.clone()),
                None => None,
            };
            match sap_server::cluster::start(cluster_config, pipeline.as_ref()).await {
                Ok(handle) => {
                    tracing::info!(
                        node_id = %handle.node_id(),
                        "cluster runtime started"
                    );
                    Some(handle)
                }
                Err(error) => {
                    tracing::error!(
                        %error,
                        "cluster runtime failed to start; continuing without cluster coordination"
                    );
                    None
                }
            }
        }
        None => None,
    };
    let model_load = Arc::new(AtomicU32::new(0));
    if let Some(handle) = &cluster_handle {
        sap_server::cluster::spawn_load_reporter(handle.clone(), model_load.clone());
    }
    let live_transcriber: Option<Arc<dyn Transcriber>> = if config.live_models.is_configured() {
        let router = sap_processing::LiveModelRouter::new(config.live_models.clone())
            .with_token(internal_token.clone());
        Some(Arc::new(router) as Arc<dyn Transcriber>)
    } else if model_runtime.is_some() {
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
    let live_transcriber: Option<Arc<dyn Transcriber>> = live_transcriber.map(|transcriber| {
        Arc::new(sap_server::cluster::LoadTrackingTranscriber::new(
            transcriber,
            model_load.clone(),
        )) as Arc<dyn Transcriber>
    });
    let correction_transcriber: Option<Arc<dyn Transcriber>> = config
        .asr_primary_url
        .clone()
        .map(|url| {
            let client = PrimaryHttpTranscriber::new(url);
            let client = match &internal_token {
                Some(token) => client.with_token(token),
                None => client,
            };
            Arc::new(client) as Arc<dyn Transcriber>
        })
        .or_else(|| live_transcriber.clone())
        .or_else(|| {
            model_runtime.as_ref().map(|runtime| {
                Arc::new(sap_server::model_pipeline::DynamicTranscriber::new(
                    runtime.clone(),
                )) as Arc<dyn Transcriber>
            })
        });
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
    if config.api {
        let models = sap_server::models::ModelStore::from_env().map(Arc::new);
        let state = api::AppState {
            store: store.clone(),
            auth: auth.clone(),
            audio_stores: config.audio_stores.clone(),
            speaker_sources: config.speaker_sources.clone(),
            embedder: embedder.clone(),
            live_transcriber: live_transcriber.clone(),
            pipeline: model_runtime.clone(),
            tts: tts.clone(),
            agent: agent.clone(),
            acoustic_wake: acoustic_wake.clone(),
            models,
            compliance: runtime_compliance,
        };
        let bind = config.bind;
        let app = api::router(state);
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::bind(bind)
                .await
                .expect("bind API listener");
            tracing::info!(%bind, "API listening");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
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
                Box::new(
                    MultiModelTranscriber::new(models)
                        .with_qa_flag_threshold(config.qa_flag_threshold),
                )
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
        let transcriber: Arc<dyn Transcriber> = Arc::new(
            sap_server::cluster::LoadTrackingTranscriber::new(transcriber, model_load.clone()),
        );
        let webhook_store = store.clone();
        tokio::spawn(async move {
            webhook::run_worker(webhook_store).await;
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
        for index in 0..config.worker_concurrency {
            let store = store.clone();
            let audio_stores = config.audio_stores.clone();
            let transcriber = transcriber.clone();
            let embedder = embedder.clone();
            let speaker_sources = config.speaker_sources.clone();
            let worker_id = format!("{}-{index}", config.worker_id);
            let queues = config.worker_queues.clone();
            let assembly_store = store.clone();
            let assembly_destinations = audio_stores.clone();
            tokio::spawn(async move {
                worker::run(
                    store,
                    audio_stores,
                    transcriber,
                    embedder,
                    speaker_sources,
                    queues,
                    worker_id,
                    worker_compliance_profile,
                    embedder_compliance,
                    default_requirements,
                )
                .await;
            });
            let assembly_queues = config.worker_queues.clone();
            tokio::spawn(async move {
                worker::run_session_assembly(
                    assembly_store,
                    assembly_destinations,
                    assembly_queues,
                    format!("assembly-{index}"),
                )
                .await;
            });
        }
        if let Some(correction_transcriber) = correction_transcriber {
            let slots = config.rolling_correction_concurrency;
            for index in 0..slots {
                let store = store.clone();
                let audio_stores = config.audio_stores.clone();
                let transcriber = correction_transcriber.clone();
                let worker_id = format!("{}-rolling-{index}", config.worker_id);
                tokio::spawn(async move {
                    sap_server::correction::run(store, audio_stores, transcriber, worker_id).await;
                });
            }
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

    tokio::signal::ctrl_c().await?;
    if let Some(handle) = cluster_handle
        && let Err(error) = handle.shutdown().await
    {
        tracing::warn!(%error, "cluster shutdown failed");
    }
    Ok(())
}
