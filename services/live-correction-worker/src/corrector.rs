//! High-accuracy re-transcription of audio windows via the primary ASR service.
//!
//! Completed turns are re-decoded with the vLLM-served Qwen3-ASR model and
//! streamed back to clients as rolling `correction` events. Each re-decode is
//! bounded by a window timeout so a slow model service never stalls the loop.

use std::time::{Duration, Instant};

use sap_model::asr_primary::{AsrPrimaryClient, PrimaryTranscriptResult, VllmAsrClient};

/// Re-transcribe a completed audio window with the primary ASR client.
///
/// Wraps [`VllmAsrClient::transcribe`] in an outer timeout on top of the
/// client's own 60-second request timeout and 3-attempt retry policy.
///
/// # Errors
///
/// * The window timeout expires → `"asr-primary correction timed out after {timeout:?}"`.
/// * The client reports a transport/server error (after its internal retries) → that error.
pub async fn retranscribe_window(
    client: &VllmAsrClient,
    run_id: &str,
    audio_bytes: &[u8],
    timeout: Duration,
) -> Result<PrimaryTranscriptResult, String> {
    let ctx = sap_otel::UsageContext::default();
    let start = Instant::now();
    let result = tokio::time::timeout(timeout, client.transcribe(audio_bytes, None, None)).await;
    let elapsed = start.elapsed();

    let meter = sap_otel::usage_meter();
    meter.record_model(
        run_id,
        &ctx,
        "qwen3-asr",
        "",
        0.0,
        audio_bytes.len() as u64,
        elapsed,
    );
    meter.record_stage(run_id, &ctx, "live_correction", elapsed);

    match result {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(err)) => Err(err),
        Err(_elapsed) => Err(format!(
            "asr-primary correction timed out after {timeout:?}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A valid OpenAI-shaped chat completion response with two tokens.
    fn success_body() -> serde_json::Value {
        serde_json::json!({
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "hello world" }]
                },
                "logprobs": [
                    { "token": "hello", "logprob": -0.1,
                      "top_logprobs": [{ "token": "hello", "logprob": -0.1 }] },
                    { "token": " world", "logprob": -0.1,
                      "top_logprobs": [{ "token": " world", "logprob": -0.1 }] }
                ],
                "finish_reason": "stop"
            }]
        })
    }

    #[tokio::test]
    async fn test_retranscribe_success() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let result =
            retranscribe_window(&client, "test-run", b"fake audio", Duration::from_secs(5))
                .await
                .unwrap();

        assert_eq!(result.text, "hello world");
        assert_eq!(result.tokens.len(), 2);
        assert!(result.confidence > 0.0);
    }

    #[tokio::test]
    async fn test_retranscribe_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(10))
                    .set_body_json(success_body()),
            )
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let error = retranscribe_window(
            &client,
            "test-run",
            b"fake audio",
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();

        assert!(error.contains("timed out"), "unexpected error: {error}");
    }

    #[tokio::test]
    async fn test_retranscribe_server_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(503).set_body_string("overloaded"))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let error = retranscribe_window(&client, "test-run", b"fake audio", Duration::from_secs(5))
            .await
            .unwrap_err();

        assert!(!error.is_empty());
    }

    #[tokio::test]
    async fn test_retranscribe_empty_audio() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": { "content": [] },
                    "logprobs": []
                }]
            })))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let result =
            retranscribe_window(&client, "test-run", b"fake audio", Duration::from_secs(5))
                .await
                .unwrap();

        assert_eq!(result.text, "");
        assert!(result.tokens.is_empty());
        assert!((result.confidence - 1.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn test_retranscribe_language_propagated() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let result =
            retranscribe_window(&client, "test-run", b"fake audio", Duration::from_secs(5))
                .await
                .unwrap();

        assert_eq!(result.language, "en");
    }
}
