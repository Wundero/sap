use std::sync::Arc;

use sap_processing::{
    ChunkedTranscriber, Embedder, HttpDiarizer, HttpEmbedder, MultiModelTranscriber,
    PrimaryHttpTranscriber, ProcessingPipeline, SecondaryHttpTranscriber, TertiaryHttpTranscriber,
    Transcriber,
};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::config::Config;
use sap_server::retention;
use sap_server::tts::TtsService;
use sap_server::worker;
use sap_store::Store;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let config = Config::load()?;
    let store = Store::connect(&config.database_url).await?;

    let embedder: Option<Arc<dyn Embedder>> = config
        .embedding_url
        .clone()
        .map(|url| Arc::new(HttpEmbedder::new(url)) as Arc<dyn Embedder>);
    let live_transcriber: Option<Arc<dyn Transcriber>> = config
        .asr_url
        .clone()
        .map(|url| Arc::new(SecondaryHttpTranscriber::new(url)) as Arc<dyn Transcriber>)
        .or_else(|| {
            config
                .asr_primary_url
                .clone()
                .map(|url| Arc::new(PrimaryHttpTranscriber::new(url)) as Arc<dyn Transcriber>)
        })
        .or_else(|| {
            config
                .asr_tertiary_url
                .clone()
                .map(|url| Arc::new(TertiaryHttpTranscriber::new(url)) as Arc<dyn Transcriber>)
        });
    let tts = (config.tts_primary_url.is_some() || config.tts_fallback_url.is_some()).then(|| {
        Arc::new(TtsService::new(
            config.tts_primary_url.clone(),
            config.tts_fallback_url.clone(),
            config.tts_default_voice.clone(),
        ))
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
        Arc::new(AgentService::new(
            url,
            config.llm_model.clone(),
            config.llm_api_key.clone(),
            config.llm_system_prompt.clone(),
        ))
    });
    if let Some(sender) = tts.as_ref().map(|service| service.cancel_sender()) {
        let database_url = config.database_url.clone();
        tokio::spawn(async move {
            sap_server::tts::listen_cancellations(database_url, sender).await;
        });
    }
    if config.api {
        let models = sap_server::models::ModelStore::from_env().map(Arc::new);
        let state = api::AppState {
            store: store.clone(),
            audio_stores: config.audio_stores.clone(),
            embedder: embedder.clone(),
            live_transcriber: live_transcriber.clone(),
            tts: tts.clone(),
            agent: agent.clone(),
            acoustic_wake: acoustic_wake.clone(),
            models,
        };
        let bind = config.bind;
        let app = api::router(state);
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::bind(bind)
                .await
                .expect("bind API listener");
            tracing::info!(%bind, "API listening");
            axum::serve(listener, app).await.expect("API server failed");
        });
    }

    if config.worker {
        let mut models: Vec<(Box<dyn Transcriber>, f32)> = Vec::new();
        if let Some(url) = config.asr_primary_url.clone() {
            models.push((
                Box::new(PrimaryHttpTranscriber::new(url)),
                config.asr_primary_weight,
            ));
        }
        if let Some(url) = config.asr_tertiary_url.clone() {
            models.push((
                Box::new(TertiaryHttpTranscriber::new(url)),
                config.asr_tertiary_weight,
            ));
        }
        if let Some(url) = config.asr_url.clone() {
            models.push((
                Box::new(SecondaryHttpTranscriber::new(url)),
                config.asr_secondary_weight,
            ));
        }
        let base: Box<dyn Transcriber> = if models.len() == 1 {
            models.remove(0).0
        } else {
            Box::new(MultiModelTranscriber::new(models))
        };
        let chunked: Box<dyn Transcriber> =
            Box::new(ChunkedTranscriber::new(base, config.asr_window_ms));
        let transcriber: Arc<dyn Transcriber> = match config.diarization_url.clone() {
            Some(diarization_url) => Arc::new(ProcessingPipeline::new(
                chunked,
                Some(Box::new(HttpDiarizer::new(diarization_url))),
            )),
            None => Arc::from(chunked),
        };
        for index in 0..config.worker_concurrency {
            let store = store.clone();
            let audio_stores = config.audio_stores.clone();
            let transcriber = transcriber.clone();
            let embedder = embedder.clone();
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
                    queues,
                    worker_id,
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
    Ok(())
}
