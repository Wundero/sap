use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;

/// Maximum number of request attempts before giving up.
const MAX_ATTEMPTS: u32 = 3;

/// Maximum prompt length sent to asr-primary, in characters (not bytes).
///
/// Qwen3-ASR treats the prompt as scene-setting context, not as content to
/// reproduce. Long prompts dilute the keyterm guidance items that follow and
/// waste token budget, so anything past this cap is truncated (on a `char`
/// boundary — never mid-codepoint) before the request body is built.
const MAX_PROMPT_CHARS: usize = 512;

/// A single recognized token with an associated confidence score.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Token {
    /// Token text.
    pub text: String,
    /// Confidence score in `[0.0, 1.0]`.
    pub confidence: f64,
    /// Start time in seconds (always `0.0`; the vLLM service emits no timestamps).
    pub start: f64,
    /// End time in seconds (always `0.0`).
    pub end: f64,
}

/// The result of a primary transcription request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PrimaryTranscriptResult {
    /// Full transcript text.
    pub text: String,
    /// Per-token details.
    pub tokens: Vec<Token>,
    /// Language code (always `"en"`; the vLLM service returns no language).
    pub language: String,
    /// Mean token confidence.
    pub confidence: f64,
}

/// Client contract for the primary (vLLM-served Qwen3-ASR) service.
#[async_trait]
pub trait AsrPrimaryClient: Send + Sync {
    /// Transcribe raw audio, optionally biasing recognition with key terms and
    /// scene-setting `prompt` context.
    ///
    /// # Errors
    ///
    /// Returns a string error on transport failure, non-2xx status, or an
    /// unparseable response.
    async fn transcribe(
        &self,
        audio_bytes: &[u8],
        keyterms: Option<&[String]>,
        prompt: Option<&str>,
    ) -> Result<PrimaryTranscriptResult, String>;
}

/// HTTP client for the vLLM-served Qwen3-ASR model (`POST /v1/chat/completions`).
pub struct VllmAsrClient {
    client: reqwest::Client,
    base_url: String,
    timeout: Duration,
}

impl VllmAsrClient {
    /// Build a client against `base_url` with a 60-second request timeout.
    #[must_use]
    pub fn new(base_url: String) -> Self {
        Self::with_timeout(base_url, Duration::from_secs(60))
    }

    /// Build a client with a custom request timeout.
    fn with_timeout(base_url: String, timeout: Duration) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
            timeout,
        }
    }
}

/// A single entry in the OpenAI-shaped `logprobs` array.
#[derive(Debug, Deserialize)]
struct LogprobEntry {
    token: String,
    logprob: f64,
}

/// One content item in an assistant message.
#[derive(Debug, Deserialize)]
struct ContentItem {
    #[serde(rename = "type")]
    item_type: String,
    #[serde(default)]
    text: Option<String>,
}

/// The assistant message inside a choice.
#[derive(Debug, Deserialize)]
struct ResponseMessage {
    #[serde(default)]
    content: Vec<ContentItem>,
}

/// A single choice in the chat completion response.
#[derive(Debug, Deserialize)]
struct Choice {
    message: ResponseMessage,
    #[serde(default)]
    logprobs: Vec<LogprobEntry>,
}

/// The chat completion response envelope.
#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

/// Build the JSON request body for the chat completions endpoint.
///
/// The prompt (when `Some` and non-empty) is emitted as its own content item
/// after the transcription instruction and before the keyterm guidance item —
/// never merged into the guidance sentence.
fn build_request_body(
    audio_bytes: &[u8],
    keyterms: Option<&[String]>,
    prompt: Option<&str>,
) -> serde_json::Value {
    let audio_b64 = STANDARD.encode(audio_bytes);
    let mut content = vec![
        serde_json::json!({ "type": "audio", "audio": audio_b64 }),
        serde_json::json!({ "type": "text", "text": "Transcribe the audio." }),
    ];
    if let Some(scene) = prompt.filter(|p| !p.is_empty()) {
        let capped: String = scene.chars().take(MAX_PROMPT_CHARS).collect();
        content.push(serde_json::json!({ "type": "text", "text": capped }));
    }
    if let Some(terms) = keyterms.filter(|terms| !terms.is_empty()) {
        let guidance = terms.join(",");
        content.push(serde_json::json!({
            "type": "text",
            "text": format!("Use these key terms for guidance: {guidance}"),
        }));
    }
    serde_json::json!({
        "model": "qwen3-asr",
        "messages": [{ "role": "user", "content": content }],
        "logprobs": true,
        "top_logprobs": 1,
        "max_tokens": 1024,
        "temperature": 0.0,
    })
}

/// Parse a successful chat completion response into a transcription result.
async fn parse_response(resp: reqwest::Response) -> Result<PrimaryTranscriptResult, String> {
    let chat: ChatResponse = resp.json().await.map_err(|e| e.to_string())?;
    let choice = chat
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| "asr-primary returned no choices".to_string())?;

    let text = choice
        .message
        .content
        .iter()
        .filter(|item| item.item_type == "text")
        .filter_map(|item| item.text.as_deref())
        .collect::<Vec<_>>()
        .join("");

    let tokens: Vec<Token> = choice
        .logprobs
        .iter()
        .map(|entry| Token {
            text: entry.token.clone(),
            confidence: entry.logprob.exp(),
            start: 0.0,
            end: 0.0,
        })
        .collect();

    let confidence = confidence_from_logprobs(&choice.logprobs);

    Ok(PrimaryTranscriptResult {
        text,
        tokens,
        language: "en".to_string(),
        confidence,
    })
}

/// Compute the mean token confidence from a list of logprob entries.
///
/// Returns `1.0` when there are no tokens.
fn confidence_from_logprobs(logprobs: &[LogprobEntry]) -> f64 {
    if logprobs.is_empty() {
        return 1.0;
    }
    let mut sum = 0.0;
    let mut count = 0.0_f64;
    for entry in logprobs {
        sum += entry.logprob;
        count += 1.0;
    }
    (sum / count).exp()
}

#[async_trait]
impl AsrPrimaryClient for VllmAsrClient {
    async fn transcribe(
        &self,
        audio_bytes: &[u8],
        keyterms: Option<&[String]>,
        prompt: Option<&str>,
    ) -> Result<PrimaryTranscriptResult, String> {
        let url = format!("{}/v1/chat/completions", self.base_url);
        let body = build_request_body(audio_bytes, keyterms, prompt);

        let mut last_error = String::new();
        for attempt in 0..MAX_ATTEMPTS {
            match self
                .client
                .post(&url)
                .timeout(self.timeout)
                .json(&body)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => return parse_response(resp).await,
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    return Err(format!("asr-primary returned {status}: {text}"));
                }
                Err(err) => {
                    last_error = err.to_string();
                    if attempt + 1 < MAX_ATTEMPTS {
                        sleep(Duration::from_secs(1 << attempt)).await;
                    }
                }
            }
        }
        Err(format!(
            "asr-primary request failed after {MAX_ATTEMPTS} attempts: {last_error}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

    /// A matcher that rejects bodies containing the given substring.
    struct BodyDoesNotContain(String);

    impl Match for BodyDoesNotContain {
        fn matches(&self, request: &Request) -> bool {
            !String::from_utf8_lossy(&request.body).contains(&self.0)
        }
    }

    fn short_timeout_client(base_url: String) -> VllmAsrClient {
        VllmAsrClient::with_timeout(base_url, Duration::from_secs(1))
    }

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
    async fn test_transcribe_success() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let result = client.transcribe(b"fake audio", None, None).await.unwrap();

        assert_eq!(result.text, "hello world");
        assert_eq!(result.language, "en");
        assert_eq!(result.tokens.len(), 2);
        assert_eq!(result.tokens[0].text, "hello");
        assert!((result.tokens[0].confidence - 0.904_837).abs() < 1e-4);
        assert!((result.confidence - 0.904_837).abs() < 1e-4);
    }

    #[tokio::test]
    async fn test_transcribe_with_keyterms() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_string_contains("Use these key terms for guidance"))
            .and(body_string_contains("alpha"))
            .and(body_string_contains("beta"))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let keyterms = vec!["alpha".to_string(), "beta".to_string()];
        let result = client
            .transcribe(b"fake audio", Some(&keyterms), None)
            .await
            .unwrap();
        assert_eq!(result.text, "hello world");
    }

    #[tokio::test]
    async fn test_transcribe_with_prompt() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_string_contains("A board meeting about drug safety."))
            .and(body_string_contains("Use these key terms for guidance"))
            .and(body_string_contains("alpha"))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let keyterms = vec!["alpha".to_string()];
        let result = client
            .transcribe(
                b"fake audio",
                Some(&keyterms),
                Some("A board meeting about drug safety."),
            )
            .await
            .unwrap();
        assert_eq!(result.text, "hello world");
    }

    #[tokio::test]
    async fn test_transcribe_truncates_overlong_prompt() {
        let server = MockServer::start().await;
        let long_prompt = "x".repeat(MAX_PROMPT_CHARS + 100);
        let expected_prefix = "x".repeat(MAX_PROMPT_CHARS);
        let overhang = "x".repeat(MAX_PROMPT_CHARS + 1);

        // The truncated prefix must reach the wire; the overhang must not.
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_string_contains(&expected_prefix))
            .and(BodyDoesNotContain(overhang))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let result = client
            .transcribe(b"fake audio", None, Some(&long_prompt))
            .await
            .unwrap();
        assert_eq!(result.text, "hello world");
    }

    #[tokio::test]
    async fn test_transcribe_prompt_empty_omits_prompt_item() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(BodyDoesNotContain("A board meeting".to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let result = client
            .transcribe(b"fake audio", None, Some(""))
            .await
            .unwrap();
        assert_eq!(result.text, "hello world");
    }

    #[tokio::test]
    async fn test_transcribe_server_error_500() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let client = VllmAsrClient::new(server.uri());
        let error = client
            .transcribe(b"fake audio", None, None)
            .await
            .unwrap_err();
        assert!(error.contains("500"));
    }

    #[tokio::test]
    async fn test_transcribe_retry_on_timeout() {
        let server = MockServer::start().await;

        // First attempt times out: response delayed past the client timeout.
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3)))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        // Second attempt succeeds.
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(success_body()))
            .mount(&server)
            .await;

        let client = short_timeout_client(server.uri());
        let result = client.transcribe(b"fake audio", None, None).await.unwrap();
        assert_eq!(result.text, "hello world");
    }

    #[test]
    fn test_build_request_body_prompt_placement_and_multibyte_truncation() {
        let audio = b"fake audio";
        let keyterms = vec!["CBT".to_string()];

        // Prompt present: 4 items — audio, instruction, prompt, guidance.
        let body = build_request_body(audio, Some(&keyterms), Some("Scene set."));
        let items = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["type"], "audio");
        assert_eq!(items[1]["text"], "Transcribe the audio.");
        assert_eq!(items[2]["text"], "Scene set.");
        assert!(items[3]["text"].as_str().unwrap().contains("CBT"));

        // Prompt None: 3 items, no prompt item.
        let body = build_request_body(audio, Some(&keyterms), None);
        assert_eq!(body["messages"][0]["content"].as_array().unwrap().len(), 3);

        // Multibyte truncation: 513 two-byte chars → exactly 512 chars, intact.
        let long: String = "é".repeat(MAX_PROMPT_CHARS + 1);
        let body = build_request_body(audio, None, Some(&long));
        let prompt = body["messages"][0]["content"].as_array().unwrap()[2]["text"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(prompt.chars().count(), MAX_PROMPT_CHARS);
        assert_eq!(prompt.len(), MAX_PROMPT_CHARS * 2);
    }

    #[test]
    fn test_logprob_to_confidence() {
        let entry = LogprobEntry {
            token: "a".to_string(),
            logprob: -1.0,
        };
        assert!((confidence_from_logprobs(&[entry]) - 0.367_879).abs() < 1e-4);

        let entry = LogprobEntry {
            token: "b".to_string(),
            logprob: -0.1,
        };
        assert!((confidence_from_logprobs(&[entry]) - 0.904_837).abs() < 1e-4);
    }
}
