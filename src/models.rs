use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Deserialize)]
pub struct ModelItem {
    pub id: String,
    /// OpenRouter and Together report the full window here.
    #[serde(default)]
    context_length: Option<Value>,
    /// Groq's spelling.
    #[serde(default)]
    context_window: Option<Value>,
    /// Mistral's spelling.
    #[serde(default)]
    max_context_length: Option<Value>,
    /// vLLM's spelling.
    #[serde(default)]
    max_model_len: Option<Value>,
    /// LiteLLM's input-token limit.
    #[serde(default)]
    max_input_tokens: Option<Value>,
    /// OpenRouter also exposes a provider-specific limit here.
    #[serde(default)]
    top_provider: Option<TopProvider>,
}

#[derive(Deserialize)]
struct TopProvider {
    #[serde(default)]
    context_length: Option<Value>,
}

impl ModelItem {
    /// The model's context window, when the provider advertises one.
    ///
    /// Field names are not standardized across OpenAI-compatible servers, so
    /// this checks the common spellings and ignores zero/missing values. When
    /// several are present, the smallest wins: OpenRouter, for example, reports
    /// a model-wide limit plus a smaller provider-specific one. The values are
    /// kept as JSON so a provider that reports a string (or a non-numeric
    /// value) does not break the whole model list.
    pub fn context_window(&self) -> Option<usize> {
        let nested = self
            .top_provider
            .as_ref()
            .and_then(|provider| provider.context_length.as_ref());
        [
            self.context_length.as_ref(),
            self.context_window.as_ref(),
            self.max_context_length.as_ref(),
            self.max_model_len.as_ref(),
            self.max_input_tokens.as_ref(),
            nested,
        ]
        .into_iter()
        .flatten()
        .filter_map(tokens)
        .min()
    }
}

fn tokens(value: &Value) -> Option<usize> {
    let tokens = match value {
        Value::Number(_) => value.as_u64()?,
        Value::String(text) => text.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    if tokens == 0 {
        return None;
    }
    usize::try_from(tokens).ok()
}

#[derive(Deserialize)]
pub struct ModelsResponse {
    pub data: Vec<ModelItem>,
}

pub async fn fetch_models(
    client: &Client,
    base_url: &str,
    api_key: &str,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    let clean_base = base_url.trim_end_matches('/');
    let models_url = format!("{}/models", clean_base);

    let mut req = client.get(&models_url);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }

    let res: ModelsResponse = req.send().await?.error_for_status()?.json().await?;
    Ok(res)
}

/// Same as [`fetch_models`], but bounded so a hung `/models` endpoint cannot
/// freeze an interactive `/models` or `/provider` command indefinitely.
pub async fn fetch_models_timeout(
    client: &Client,
    base_url: &str,
    api_key: &str,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    match tokio::time::timeout(
        Duration::from_secs(10),
        fetch_models(client, base_url, api_key),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err("models request timed out after 10 seconds".into()),
    }
}

#[cfg(test)]
#[path = "../test/models.rs"]
mod tests;
