use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

use chat::retry::{Failure, retry_after_seconds, wait_before_retry};
use chat::{ANTHROPIC_API_VERSION, Dialect};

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
    /// Anthropic's Models API exposes the input window here on a model object.
    ///
    /// Only Anthropic reports it at the top level, so it is its own field rather
    /// than folded into the generic `max_input_tokens` lookup, where it would also
    /// shadow a nested per-model entry that should win.
    #[serde(default)]
    anthropic: Option<AnthropicLimits>,
    /// Filled in from a provider's management API when its compatible
    /// `/models` response omits a limit.
    #[serde(skip)]
    context_window_hint: Option<usize>,
}

#[derive(Deserialize)]
struct TopProvider {
    #[serde(default)]
    context_length: Option<Value>,
}

#[derive(Deserialize)]
struct AnthropicLimits {
    #[serde(default)]
    max_input_tokens: Option<Value>,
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
        let anthropic = self
            .anthropic
            .as_ref()
            .and_then(|limits| limits.max_input_tokens.as_ref());
        [
            self.context_length.as_ref(),
            self.context_window.as_ref(),
            self.max_context_length.as_ref(),
            self.max_model_len.as_ref(),
            self.max_input_tokens.as_ref(),
            nested,
            anthropic,
        ]
        .into_iter()
        .flatten()
        .filter_map(tokens)
        .chain(self.context_window_hint)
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

/// How many models one page of the interactive `/models` listing shows.
pub const MODELS_PER_PAGE: usize = 20;

/// One page of [`MODELS_PER_PAGE`] items: the slice for the zero-based `page`
/// and the total page count. `page` clamps to the last page; an empty list has
/// zero pages.
pub fn models_page<T>(items: &[T], page: usize) -> (&[T], usize) {
    let pages = items.len().div_ceil(MODELS_PER_PAGE);
    if pages == 0 {
        return (&[], 0);
    }
    let page = page.min(pages - 1);
    let start = page * MODELS_PER_PAGE;
    let end = (start + MODELS_PER_PAGE).min(items.len());
    (&items[start..end], pages)
}

/// Some providers expose per-model limits on a management API, not on the
/// OpenAI-compatible `/models` endpoint. The management root is the base URL
/// without the `/compatible-mode/v1` suffix.
fn management_root(base_url: &str) -> Option<String> {
    base_url
        .trim_end_matches('/')
        .strip_suffix("/compatible-mode/v1")
        .map(str::to_string)
}

#[derive(Deserialize)]
struct ManagementResponse {
    output: ManagementOutput,
}

#[derive(Deserialize)]
struct ManagementOutput {
    total: usize,
    page_no: usize,
    page_size: usize,
    #[serde(default)]
    models: Vec<ManagementModel>,
}

#[derive(Deserialize)]
struct ManagementModel {
    model: String,
    #[serde(default)]
    model_info: Option<ManagementInfo>,
}

#[derive(Deserialize)]
struct ManagementInfo {
    #[serde(default)]
    context_window: Option<Value>,
    #[serde(default)]
    max_input_tokens: Option<Value>,
}

/// Copies the management API's limits onto the matching model entries.
fn apply_management_limits(models: &mut ModelsResponse, response: &ManagementResponse) {
    let limits: HashMap<&str, usize> = response
        .output
        .models
        .iter()
        .filter_map(|model| {
            let info = model.model_info.as_ref()?;
            let window = info
                .context_window
                .as_ref()
                .and_then(tokens)
                .or_else(|| info.max_input_tokens.as_ref().and_then(tokens))?;
            Some((model.model.as_str(), window))
        })
        .collect();

    for model in &mut models.data {
        if let Some(window) = limits.get(model.id.as_str()) {
            model.context_window_hint = Some(*window);
        }
    }
}

/// Best-effort enrichment when the compatible `/models` response omits limits.
///
/// Some providers still report the real window per model on a management API;
/// paginate it and merge the values. Any failure is ignored: a provider that
/// does not expose this API simply keeps whatever the compatible response
/// advertised.
async fn enrich_context_windows(
    client: &Client,
    base_url: &str,
    api_key: &str,
    models: &mut ModelsResponse,
) {
    let Some(root) = management_root(base_url) else {
        return;
    };
    if models
        .data
        .iter()
        .all(|model| model.context_window().is_some())
    {
        return;
    }

    let budget = Duration::from_secs(4);
    let _ = tokio::time::timeout(budget, async {
        let mut page = 1usize;
        loop {
            let url = format!("{}/api/v1/models?page_no={}&page_size=100", root, page);
            let mut request = client.get(&url);
            if !api_key.is_empty() {
                request = request.bearer_auth(api_key);
            }
            let response = match request.send().await {
                Ok(response) if response.status().is_success() => response,
                _ => break,
            };
            let parsed = match response.json::<ManagementResponse>().await {
                Ok(parsed) => parsed,
                Err(_) => break,
            };
            apply_management_limits(models, &parsed);
            let fetched = parsed
                .output
                .page_no
                .saturating_mul(parsed.output.page_size);
            if parsed.output.models.is_empty() || fetched >= parsed.output.total || page >= 10 {
                break;
            }
            page += 1;
        }
    })
    .await;
}

/// How many times a models request is attempted before giving up.
///
/// Lower than the chat turn's budget on purpose: `/models` is an interactive
/// command the user is waiting on, not work whose loss costs a whole turn, so it
/// gives up sooner. The backoff and `Retry-After` handling are the chat turn's
/// (`chat::retry`), so the two cannot drift apart again.
const MAX_ATTEMPTS: usize = 3;
/// Per-attempt bound so one hung provider cannot consume every retry.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest `Retry-After` a `/models` fetch will honour: shorter than the
/// chat turn's clamp, because the whole command is bounded by
/// [`fetch_models_timeout`].
const RETRY_MAX_WAIT: Duration = Duration::from_secs(10);

/// Fetches the provider's model list, retrying transient failures.
///
/// Connection errors, per-attempt timeouts, `429`, and `5xx` responses are
/// retried with exponential backoff, honouring a numeric `Retry-After`. Other
/// client errors and malformed responses are returned immediately: retrying
/// them would only hide the real problem.
///
/// `dialect` selects the credential headers. Every endpoint answers `GET
/// {base}/models` with the same `{"data":[{"id":…}]}` body (Anthropic's at
/// `https://api.anthropic.com/v1/models`), but Anthropic authenticates with
/// `x-api-key` plus a required `anthropic-version` header rather than a bearer
/// token, so a bearer-only request is a 401 there.
pub async fn fetch_models(
    client: &Client,
    base_url: &str,
    api_key: &str,
    dialect: Dialect,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    let clean_base = base_url.trim_end_matches('/');
    let models_url = format!("{}/models", clean_base);
    let mut last_error = Failure::Connection {
        detail: "models request failed".to_string(),
    };

    for attempt in 0..MAX_ATTEMPTS {
        let mut req = client.get(&models_url);
        if !api_key.is_empty() {
            req = match dialect {
                Dialect::Anthropic => req
                    .header("x-api-key", api_key)
                    .header("anthropic-version", ANTHROPIC_API_VERSION),
                _ => req.bearer_auth(api_key),
            };
        }

        let response = match tokio::time::timeout(ATTEMPT_TIMEOUT, req.send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                last_error = Failure::from_transport(&error, error.to_string());
                if attempt + 1 < MAX_ATTEMPTS {
                    tokio::time::sleep(wait_before_retry(None, attempt, Some(RETRY_MAX_WAIT)))
                        .await;
                }
                continue;
            }
            Err(_) => {
                last_error = Failure::Timeout {
                    detail: format!(
                        "models request timed out after {} seconds",
                        ATTEMPT_TIMEOUT.as_secs()
                    ),
                };
                if attempt + 1 < MAX_ATTEMPTS {
                    tokio::time::sleep(wait_before_retry(None, attempt, Some(RETRY_MAX_WAIT)))
                        .await;
                }
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let wait = retry_after_seconds(response.headers()).map(Duration::from_secs);
            let body = response.text().await.unwrap_or_default();
            last_error = Failure::from_status(status, body, wait);
            // Same rule as the chat turn: a provider asking for longer than this
            // command will wait is not going to answer in it.
            let too_long = last_error
                .wait()
                .zip(Some(RETRY_MAX_WAIT))
                .is_some_and(|(wait, max)| wait > max);
            if last_error.is_retryable() && !too_long && attempt + 1 < MAX_ATTEMPTS {
                let delay = last_error
                    .wait()
                    .map(|wait| wait.min(RETRY_MAX_WAIT))
                    .unwrap_or_else(|| wait_before_retry(None, attempt, Some(RETRY_MAX_WAIT)));
                tokio::time::sleep(delay).await;
                continue;
            }
            return Err(last_error.message("models request").into());
        }

        return match response.json::<ModelsResponse>().await {
            Ok(mut models) => {
                enrich_context_windows(client, clean_base, api_key, &mut models).await;
                Ok(models)
            }
            Err(error) => Err(Failure::malformed(format!(
                "failed to parse models response: {}",
                error
            ))
            .message("models request")
            .into()),
        };
    }

    Err(last_error.message("models request").into())
}

/// Same as [`fetch_models`], but with an overall deadline so even a provider
/// that keeps timing out and retrying cannot freeze an interactive `/models` or
/// `/provider` command indefinitely.
pub async fn fetch_models_timeout(
    client: &Client,
    base_url: &str,
    api_key: &str,
    dialect: Dialect,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    match tokio::time::timeout(
        Duration::from_secs(10),
        fetch_models(client, base_url, api_key, dialect),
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
