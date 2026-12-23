use std::sync::Arc;

use sap_processing::{
    Embedder, HttpDiarizer, HttpEmbedder, ProcessingPipeline, SecondaryHttpTranscriber, Transcriber,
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
        .map(|url| Arc::new(SecondaryHttpTranscriber::new(url)) as Arc<dyn Transcriber>);
    let tts = (config.tts_primary_url.is_some() || config.tts_fallback_url.is_some()).then(|| {
        Arc::new(TtsService::new(
            config.tts_primary_url.clone(),
            config.tts_fallback_url.clone(),
            config.tts_default_voice.clone(),
        ))
    });

    let agent = config.llm_url.clone().map(|url| {
        Arc::new(AgentService::new(
            url,
            config.llm_model.clone(),
            config.llm_api_key.clone(),
            config.llm_system_prompt.clone(),
        ))
    });
    if config.api {
        let state = api::AppState {
            store: store.clone(),
            audio_stores: config.audio_stores.clone(),
            embedder: embedder.clone(),
            live_transcriber: live_transcriber.clone(),
            tts: tts.clone(),
            agent: agent.clone(),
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
        let asr_url = config.asr_url.ok_or("worker role requires SAP_ASR_URL")?;
        let transcriber: Arc<dyn Transcriber> = match config.diarization_url {
            Some(diarization_url) => Arc::new(ProcessingPipeline::new(
                Box::new(SecondaryHttpTranscriber::new(asr_url)),
                Some(Box::new(HttpDiarizer::new(diarization_url))),
            )),
            None => Arc::new(SecondaryHttpTranscriber::new(asr_url)),
        };
        for index in 0..config.worker_concurrency {
            let store = store.clone();
            let audio_stores = config.audio_stores.clone();
            let transcriber = transcriber.clone();
            let embedder = embedder.clone();
            let worker_id = format!("{}-{index}", config.worker_id);
            let assembly_store = store.clone();
            let assembly_destinations = audio_stores.clone();
            tokio::spawn(async move {
                worker::run(store, audio_stores, transcriber, embedder, worker_id).await;
            });
            tokio::spawn(async move {
                worker::run_session_assembly(
                    assembly_store,
                    assembly_destinations,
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
