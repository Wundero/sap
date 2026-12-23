use serde::Deserialize;
use serde_json::json;

pub struct AgentService {
    client: reqwest::Client,
    url: String,
    model: String,
    api_key: Option<String>,
    system_prompt: String,
}

impl AgentService {
    pub fn new(url: String, model: String, api_key: Option<String>, system_prompt: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            url,
            model,
            api_key,
            system_prompt,
        }
    }

    pub async fn answer(&self, user_text: &str) -> Result<String, String> {
        let mut request = self
            .client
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
            }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("LLM service returned {}", response.status()));
        }
        let parsed: ChatResponse = response.json().await.map_err(|error| error.to_string())?;
        parsed
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .filter(|content| !content.trim().is_empty())
            .ok_or_else(|| "LLM returned no content".into())
    }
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
