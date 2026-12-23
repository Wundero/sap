mod api;
mod worker;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use sap_audio_store::{AudioStore, LocalAudioStore};
use sap_processing::SecondaryHttpTranscriber;
use sap_store::Store;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let config = Config::from_env()?;
    let store = Store::connect(&config.database_url).await?;
    let audio_store: Arc<dyn AudioStore> = Arc::new(LocalAudioStore::new(&config.audio_dir));

    if config.api {
        let state = api::AppState {
            store: store.clone(),
            audio_store: audio_store.clone(),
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
        let transcriber = Arc::new(SecondaryHttpTranscriber::new(asr_url));
        for index in 0..config.worker_concurrency {
            let store = store.clone();
            let audio_store = audio_store.clone();
            let transcriber = transcriber.clone();
            let worker_id = format!("{}-{index}", config.worker_id);
            tokio::spawn(async move {
                worker::run(store, audio_store, transcriber, worker_id).await;
            });
        }
    }

    tokio::signal::ctrl_c().await?;
    Ok(())
}

struct Config {
    database_url: String,
    bind: SocketAddr,
    audio_dir: PathBuf,
    api: bool,
    worker: bool,
    asr_url: Option<String>,
    worker_id: String,
    worker_concurrency: usize,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let database_url =
            std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required".to_owned())?;
        let bind = std::env::var("SAP_BIND")
            .unwrap_or_else(|_| "0.0.0.0:8080".into())
            .parse()
            .map_err(|error| format!("invalid SAP_BIND: {error}"))?;
        let roles = std::env::var("SAP_ROLES").unwrap_or_else(|_| "api,worker".into());
        let api = roles.split(',').any(|role| role.trim() == "api");
        let worker = roles.split(',').any(|role| role.trim() == "worker");
        if !api && !worker {
            return Err("SAP_ROLES must include api and/or worker".into());
        }
        let worker_concurrency = std::env::var("SAP_WORKER_CONCURRENCY")
            .unwrap_or_else(|_| "1".into())
            .parse()
            .map_err(|error| format!("invalid SAP_WORKER_CONCURRENCY: {error}"))?;
        Ok(Self {
            database_url,
            bind,
            audio_dir: std::env::var("SAP_AUDIO_DIR")
                .unwrap_or_else(|_| "./data/audio".into())
                .into(),
            api,
            worker,
            asr_url: std::env::var("SAP_ASR_URL").ok(),
            worker_id: std::env::var("SAP_WORKER_ID")
                .unwrap_or_else(|_| format!("worker-{}", std::process::id())),
            worker_concurrency,
        })
    }
}
