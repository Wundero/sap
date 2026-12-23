use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::pin::Pin;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::lid;

const PRIMARY_LANGUAGES: &[&str] = &["en", "zh", "ja", "ko", "de", "fr", "ru", "pt", "es", "it"];
const FALLBACK_LANGUAGES: &[&str] = &[
    "ar", "da", "de", "el", "en", "es", "fi", "fr", "he", "hi", "it", "ja", "ko", "ms", "nl", "no",
    "pl", "pt", "ru", "sv", "sw", "tr", "zh",
];

pub struct TtsService {
    client: reqwest::Client,
    primary_url: Option<String>,
    fallback_url: Option<String>,
    default_voice: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TtsRequest {
    text: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    voice: Option<String>,
}

impl TtsService {
    pub fn new(
        primary_url: Option<String>,
        fallback_url: Option<String>,
        default_voice: String,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            primary_url,
            fallback_url,
            default_voice,
        }
    }

    fn tier_url(&self, language: &str) -> Option<&str> {
        let normalized = lid::normalize_language(language);
        let primary = normalized.split('-').next().unwrap_or("");
        if PRIMARY_LANGUAGES.contains(&primary)
            && let Some(url) = &self.primary_url
        {
            return Some(url);
        }
        if FALLBACK_LANGUAGES.contains(&primary) {
            return self.fallback_url.as_deref();
        }
        None
    }

    async fn open_upstream(
        &self,
        url: &str,
        text: &str,
        language: &str,
        voice: &str,
    ) -> Result<reqwest::Response, String> {
        let response = self
            .client
            .post(format!("{}/v1/audio/speech", url.trim_end_matches('/')))
            .json(&json!({
                "input": text,
                "language": language,
                "voice": voice,
                "response_format": "wav",
                "stream": true,
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("upstream returned {}", response.status()));
        }
        Ok(response)
    }
}

pub(crate) async fn tts_stream(
    State(state): State<AppState>,
    Json(request): Json<TtsRequest>,
) -> Result<Response, ApiError> {
    if request.text.trim().is_empty() {
        return Err(ApiError::BadRequest("text must not be empty".into()));
    }
    if request.text.chars().count() > 10_000 {
        return Err(ApiError::BadRequest("text exceeds 10000 characters".into()));
    }
    let tts = state
        .tts
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("TTS is not configured".into()))?;
    let language = lid::resolve_language(&request.text, request.language.as_deref())
        .ok_or_else(|| ApiError::BadRequest("could not determine language".into()))?;
    let url = tts
        .tier_url(&language)
        .ok_or_else(|| ApiError::BadRequest(format!("language not supported: {language}")))?
        .to_owned();
    let voice = request.voice.unwrap_or_else(|| tts.default_voice.clone());
    let id = Uuid::new_v4();
    state.store.create_tts_request(id).await?;

    let upstream = match tts
        .open_upstream(&url, &request.text, &language, &voice)
        .await
    {
        Ok(response) => response,
        Err(primary_error) => {
            let fallback = tts
                .fallback_url
                .as_deref()
                .filter(|fallback| *fallback != url)
                .ok_or_else(|| ApiError::BadRequest(primary_error.clone()))?;
            tts.open_upstream(fallback, &request.text, &language, &voice)
                .await
                .map_err(ApiError::BadRequest)?
        }
    };
    let store = state.store.clone();
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> =
        Box::pin(async_stream::try_stream! {
            let mut upstream = Box::pin(upstream.bytes_stream());
            while let Some(chunk) = upstream.next().await {
                if store.is_tts_request_cancelled(id).await.unwrap_or(true) {
                    break;
                }
                let chunk: Bytes = chunk.map_err(std::io::Error::other)?;
                yield chunk;
            }
        });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = StatusCode::ACCEPTED;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    response.headers_mut().insert(
        "x-tts-request-id",
        HeaderValue::from_str(&id.to_string()).expect("uuid is a valid header value"),
    );
    Ok(response)
}

pub(crate) async fn cancel_tts(
    State(state): State<AppState>,
    Path(request_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    if state.store.cancel_tts_request(request_id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound("TTS request not found".into()))
    }
}
