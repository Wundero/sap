use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

pub struct AgentService {
    client: reqwest::Client,
    url: String,
    model: String,
    api_key: Option<String>,
    internal_token: Option<String>,
    system_prompt: String,
}

impl AgentService {
    pub fn new(url: String, model: String, api_key: Option<String>, system_prompt: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            url,
            model,
            api_key,
            internal_token: None,
            system_prompt,
        }
    }

    /// Uses a service bearer token for an internal model endpoint.
    pub fn with_internal_token(mut self, token: Option<String>) -> Self {
        self.internal_token = token;
        self
    }

    /// Returns the configured LLM model identifier.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns the configured LLM service base URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    pub async fn answer(&self, user_text: &str) -> Result<String, String> {
        let mut call =
            sap_telemetry::model_call::ModelCall::start("chat", self.model.clone(), &self.url);
        let mut request = call.attach(
            self.client
                .post(format!(
                    "{}/v1/chat/completions",
                    self.url.trim_end_matches('/')
                ))
                .json(&json!({
                    "model": self.model,
                    "messages": [
                        {"role": "system", "content": self.system_prompt},
                        {"role": "user", "content": user_text}
                    ],
                    "stream": false
                })),
        );
        if let Some(key) = self.internal_token.as_ref().or(self.api_key.as_ref()) {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            call.set_error_type("http_status");
            return Err(format!("LLM service returned {}", response.status()));
        }
        call.success(None);
        let parsed: ChatResponse = response.json().await.map_err(|error| error.to_string())?;
        parsed
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .filter(|content| !content.trim().is_empty())
            .ok_or_else(|| "LLM returned no content".into())
    }

    /// Streams content tokens from an OpenAI-compatible SSE response.
    pub async fn stream_answer(
        &self,
        user_text: &str,
    ) -> Result<mpsc::Receiver<Result<String, String>>, String> {
        let mut call =
            sap_telemetry::model_call::ModelCall::start("chat", self.model.clone(), &self.url);
        let mut request = call.attach(
            self.client
                .post(format!(
                    "{}/v1/chat/completions",
                    self.url.trim_end_matches('/')
                ))
                .json(&json!({
                    "model": self.model,
                    "messages": [
                        {"role": "system", "content": self.system_prompt},
                        {"role": "user", "content": user_text}
                    ],
                    "stream": true
                })),
        );
        if let Some(key) = self.internal_token.as_ref().or(self.api_key.as_ref()) {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            call.set_error_type("http_status");
            return Err(format!("LLM service returned {}", response.status()));
        }
        call.success(None);
        let (sender, receiver) = mpsc::channel(64);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        tokio::spawn(async move {
            if !content_type.contains("text/event-stream") {
                match response.bytes().await {
                    Ok(bytes) => {
                        let text = String::from_utf8_lossy(&bytes);
                        if text.trim_start().starts_with("data:") {
                            for line in text.lines() {
                                let Some(data) = line.trim().strip_prefix("data:") else {
                                    continue;
                                };
                                let data = data.trim();
                                if data == "[DONE]" {
                                    break;
                                }
                                if let Ok(parsed) = serde_json::from_str::<StreamChunk>(data)
                                    && let Some(content) = parsed
                                        .choices
                                        .into_iter()
                                        .next()
                                        .and_then(|choice| choice.delta.content)
                                    && !content.is_empty()
                                {
                                    let _ = sender.send(Ok(content)).await;
                                }
                            }
                            return;
                        }
                        match serde_json::from_str::<ChatResponse>(&text) {
                            Ok(parsed) => {
                                if let Some(content) = parsed
                                    .choices
                                    .into_iter()
                                    .next()
                                    .map(|choice| choice.message.content)
                                {
                                    let _ = sender.send(Ok(content)).await;
                                }
                            }
                            Err(error) => {
                                let _ = sender.send(Err(error.to_string())).await;
                            }
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error.to_string())).await;
                    }
                }
                return;
            }
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = sender.send(Err(error.to_string())).await;
                        return;
                    }
                };
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(index) = buffer.find('\n') {
                    let line = buffer[..index].trim().to_owned();
                    buffer.drain(..=index);
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let data = data.trim();
                    if data == "[DONE]" {
                        return;
                    }
                    if data.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<StreamChunk>(data) {
                        Ok(parsed) => {
                            if let Some(content) = parsed
                                .choices
                                .into_iter()
                                .next()
                                .and_then(|choice| choice.delta.content)
                                && !content.is_empty()
                                && sender.send(Ok(content)).await.is_err()
                            {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = sender.send(Err(error.to_string())).await;
                            return;
                        }
                    }
                }
            }
        });
        Ok(receiver)
    }
}

/// Accumulates token deltas into complete sentences.
#[derive(Default)]
pub struct SentenceAccumulator {
    buffer: String,
}

impl SentenceAccumulator {
    /// Adds a token delta and returns any sentences completed by it.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buffer.push_str(delta);
        let mut sentences = Vec::new();
        let mut start = 0;
        for (index, character) in self.buffer.char_indices() {
            if matches!(character, '.' | '?' | '!' | '。' | '？' | '！' | '\n') {
                let end = index + character.len_utf8();
                let sentence = self.buffer[start..end].trim();
                if !sentence.is_empty() {
                    sentences.push(sentence.to_owned());
                }
                start = end;
            }
        }
        if start > 0 {
            self.buffer.drain(..start);
        }
        sentences
    }

    /// Returns any remaining text at end of stream.
    pub fn finish(&mut self) -> Option<String> {
        let remaining = self.buffer.trim().to_owned();
        self.buffer.clear();
        (!remaining.is_empty()).then_some(remaining)
    }
}

#[derive(Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
}

#[derive(Deserialize)]
struct StreamChoice {
    delta: StreamDelta,
}

#[derive(Deserialize)]
struct StreamDelta {
    content: Option<String>,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

#[cfg(test)]
mod tests {
    use super::SentenceAccumulator;

    #[test]
    fn accumulates_tokens_into_sentences() {
        let mut accumulator = SentenceAccumulator::default();
        assert!(accumulator.push("Hello").is_empty());
        assert_eq!(accumulator.push(" there. How"), vec!["Hello there."]);
        assert_eq!(accumulator.push(" are you?"), vec!["How are you?"]);
        assert_eq!(accumulator.finish(), None);
    }
}
