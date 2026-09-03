//! ASR model routing (Task 3).
//!
//! Holds the fast-tier routing table (language code -> WebSocket URL) plus the
//! fallback model URL, selects a model per turn based on the LID result, and
//! manages one WebSocket connection to the selected model for the turn's
//! duration. A failed fast-model connect degrades gracefully to the fallback.

use std::collections::HashMap;

use anyhow::Context;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::language_id::LidResult;

/// Concrete WebSocket stream type backing [`ModelConnection`].
pub type ModelSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Holds the routing table and manages per-turn model connections.
pub struct ModelRouter {
    fast_models: HashMap<String, String>,
    fallback_url: String,
    min_lid_confidence: f32,
}

/// Configuration for model routing.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ModelRouterConfig {
    /// Fallback model WebSocket URL.
    #[serde(default = "default_fallback_url")]
    pub fallback_url: String,
    /// Fast-tier language map, e.g. `{ "en": "ws://asr-live-fast-en:8080/stream" }`.
    #[serde(default)]
    pub fast_languages: HashMap<String, String>,
    /// Minimum LID confidence to trust fast-tier routing.
    #[serde(default = "default_min_lid_confidence")]
    pub min_lid_confidence: f32,
}

fn default_min_lid_confidence() -> f32 {
    0.5
}

fn default_fallback_url() -> String {
    "ws://127.0.0.1:8004/stream".to_string()
}

impl Default for ModelRouterConfig {
    fn default() -> Self {
        Self {
            fallback_url: default_fallback_url(),
            fast_languages: HashMap::new(),
            min_lid_confidence: default_min_lid_confidence(),
        }
    }
}

/// The tier of the selected ASR model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelType {
    /// Dedicated per-language fast model.
    Fast {
        /// Language code the fast model serves.
        language: String,
    },
    /// Broad multilingual fallback model.
    Fallback,
}

/// Selected model endpoint for one turn.
#[derive(Debug, Clone)]
pub struct ModelSelection {
    /// WebSocket URL of the selected model.
    pub url: String,
    /// Which tier the selection belongs to.
    pub model_type: ModelType,
}

/// Represents an active connection to an ASR model for one turn.
pub struct ModelConnection {
    stream: ModelSocket,
    model_url: String,
    model_type: ModelType,
}

impl ModelConnection {
    /// WebSocket URL this connection is attached to.
    #[must_use]
    pub fn model_url(&self) -> &str {
        &self.model_url
    }

    /// Tier of the model this connection is attached to.
    #[must_use]
    pub fn model_type(&self) -> &ModelType {
        &self.model_type
    }

    /// Split the connection into its send and receive halves.
    ///
    /// Used by the turn pipeline to forward audio on the sink half while
    /// concurrently reading transcript events from the stream half.
    pub fn split(self) -> (SplitSink<ModelSocket, Message>, SplitStream<ModelSocket>) {
        self.stream.split()
    }

    /// Send one chunk of encoded audio to the model.
    ///
    /// # Errors
    ///
    /// Returns an error if the WebSocket send fails (including after close).
    pub async fn send_audio(&mut self, audio: &[u8]) -> anyhow::Result<()> {
        self.stream
            .send(Message::Binary(audio.to_vec()))
            .await
            .context("send audio chunk to ASR model")
    }

    /// Await the next message from the model; `None` at stream end.
    pub async fn next_message(
        &mut self,
    ) -> Option<tokio_tungstenite::tungstenite::Result<Message>> {
        self.stream.next().await
    }

    /// Close the connection gracefully: send a close frame and drain.
    ///
    /// # Errors
    ///
    /// Returns an error if the close handshake cannot be written.
    pub async fn close(&mut self) -> anyhow::Result<()> {
        self.stream
            .close(None)
            .await
            .context("close ASR model connection")
    }
}

impl ModelRouter {
    /// Build a router from configuration.
    #[must_use]
    pub fn new(config: ModelRouterConfig) -> Self {
        Self {
            fast_models: config.fast_languages,
            fallback_url: config.fallback_url,
            min_lid_confidence: config.min_lid_confidence,
        }
    }

    /// Select which model to use for a given turn.
    ///
    /// Missing LID results, results below the confidence threshold, and
    /// languages without a fast-tier entry all route to the fallback model.
    #[must_use]
    pub fn select_model(&self, lid_result: Option<&LidResult>) -> ModelSelection {
        let lid = match lid_result {
            Some(r) if r.confidence >= self.min_lid_confidence => r,
            _ => {
                return ModelSelection {
                    url: self.fallback_url.clone(),
                    model_type: ModelType::Fallback,
                };
            }
        };

        if let Some(fast_url) = self.fast_models.get(&lid.language_code) {
            ModelSelection {
                url: fast_url.clone(),
                model_type: ModelType::Fast {
                    language: lid.language_code.clone(),
                },
            }
        } else {
            ModelSelection {
                url: self.fallback_url.clone(),
                model_type: ModelType::Fallback,
            }
        }
    }

    /// Connect to a model's WebSocket endpoint.
    ///
    /// On connection failure of a fast model, retry once with the fallback
    /// model so the turn degrades gracefully instead of failing outright.
    ///
    /// # Errors
    ///
    /// Returns an error if the selected model (and, for fast-tier selections,
    /// the fallback model) cannot be reached.
    pub async fn connect(&self, selection: &ModelSelection) -> anyhow::Result<ModelConnection> {
        match &selection.model_type {
            ModelType::Fallback => self.establish(&selection.url, ModelType::Fallback).await,
            ModelType::Fast { .. } => {
                if let Ok(conn) = self
                    .establish(&selection.url, selection.model_type.clone())
                    .await
                {
                    return Ok(conn);
                }

                tracing::warn!(
                    url = %selection.url,
                    "fast ASR model connect failed; retrying with fallback"
                );
                self.establish(&self.fallback_url, ModelType::Fallback)
                    .await
            }
        }
    }

    async fn establish(&self, url: &str, model_type: ModelType) -> anyhow::Result<ModelConnection> {
        let (stream, _response) = connect_async(url)
            .await
            .with_context(|| format!("connect to ASR model at {url}"))?;

        Ok(ModelConnection {
            stream,
            model_url: url.to_owned(),
            model_type,
        })
    }
}
