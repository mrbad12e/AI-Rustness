//! The three image adapters: one request and response shape each.
//!
//! They are not variations of one API, which is why the seam exists:
//!
//! | adapter | request | picture arrives as |
//! | --- | --- | --- |
//! | `openai` | `POST <base>/images/generations` | `data[].b64_json` |
//! | `open-weight` | `POST <base>/models/<owner>/<name>/predictions` | an output URL, fetched |
//! | `self-hosted` | `POST <base>/<model>` (genai) | `artifacts[].base64` |
//!
//! An adapter answers one question: given a prompt, return the bytes. Everything
//! about naming the file, checking the bytes and reporting lives in the parent module.
//!
//! The replication of a *serverless runner* is the odd one: a prediction is a job, so
//! the reply is either the finished output or an id to poll. The polling loop lives
//! here because the deadline belongs to the same exchange as the request.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ImageConfig;

/// How long one generation may take. Image models routinely need a minute; a turn
/// must not hang forever on a provider that never answers.
pub(super) const GENERATION_TIMEOUT: Duration = Duration::from_secs(300);

/// How long to wait between polls of a prediction that is still running.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Which request and response shape an image endpoint speaks.
///
/// A stored value, never guessed from the URL, for the same reason the chat dialects
/// are: one endpoint cannot be told from another by looking at it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageAdapter {
    /// OpenAI's `POST <base>/images/generations`, and any endpoint that copies it.
    #[default]
    Openai,
    /// A serverless runner built on a predictions API.
    #[serde(rename = "open-weight")]
    OpenWeight,
    /// A self-hosted route, model in the path.
    #[serde(rename = "self-hosted")]
    SelfHosted,
}

/// One request, ready to send.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) url: String,
    pub(crate) headers: Vec<(&'static str, &'static str)>,
    pub(crate) body: Value,
}

/// What one adapter builds for a prompt.
///
/// `size` is the one size setting a user writes; each adapter spells it the way its
/// endpoint wants, or ignores it when the model has its own default.
pub(crate) fn prepare(
    adapter: ImageAdapter,
    base: &str,
    model: &str,
    prompt: &str,
    size: &str,
) -> Result<Prepared, String> {
    let base = base.trim_end_matches('/');
    match adapter {
        ImageAdapter::Openai => Ok(Prepared {
            url: format!("{base}/images/generations"),
            headers: Vec::new(),
            body: json!({
                "model": model,
                "prompt": prompt,
                "size": size,
                "n": 1,
                "response_format": "b64_json",
            }),
        }),
        // The self-hosted route carries the model in the path and sizes in pixels.
        ImageAdapter::SelfHosted => {
            let (width, height) = super::parse_size(size)?;
            Ok(Prepared {
                url: format!("{base}/{model}"),
                // NIM streams unless JSON is asked for, and a stream is not the
                // JSON body the parser reads.
                headers: vec![("Accept", "application/json")],
                body: json!({ "prompt": prompt, "width": width, "height": height }),
            })
        }
        // The model-scoped route needs no version hash. Only the prompt is sent:
        // every open-weight model defines its own `input` schema, and inventing
        // `width`/`height` for one that wants `aspect_ratio` is a 422.
        ImageAdapter::OpenWeight => {
            if !model.contains('/') {
                return Err(format!(
                    "adapter 'open-weight' needs 'model = \"owner/name\"' (for example \
					 \"black-forest-labs/flux-schnell\"), got '{model}'"
                ));
            }
            Ok(Prepared {
                url: format!("{base}/models/{model}/predictions"),
                // Ask the API to hold the connection until the job settles; a slow
                // model still answers with an id, and the loop below polls it.
                headers: vec![("Prefer", "wait=60")],
                body: json!({ "input": { "prompt": prompt } }),
            })
        }
    }
}

/// What a reply body turned into.
#[derive(Debug)]
pub(crate) enum Reply {
    /// The picture is in the body, base64-encoded.
    Data(String),
    /// The provider hosts the picture; fetch this URL.
    Fetch(String),
    /// The job is still running; poll this prediction id.
    Pending(String),
}

/// Reads one reply body into the next step.
pub(crate) fn decode(adapter: ImageAdapter, body: &str) -> Result<Reply, String> {
    let parsed: ReplyBody = serde_json::from_str(body)
        .map_err(|error| format!("unexpected response shape: {error}"))?;
    match adapter {
        ImageAdapter::Openai | ImageAdapter::SelfHosted => parsed
            .first_base64()
            .map(|encoded| Reply::Data(encoded.to_string()))
            .ok_or_else(|| {
                "the response carried no image data (a provider that returns only URLs is \
				 not supported; ask for base64 output)"
                    .to_string()
            }),
        ImageAdapter::OpenWeight => parsed.prediction(),
    }
}

/// Runs one adapter end to end and returns the image bytes.
pub(crate) fn generate(
    client: &reqwest::blocking::Client,
    config: &ImageConfig,
    model: &str,
    prompt: &str,
    size: &str,
) -> Result<Vec<u8>, String> {
    let base = config.base_url.trim_end_matches('/');
    let plan = prepare(config.adapter, base, model, prompt, size)?;
    let text = post(client, &config.api_key, &plan)?;
    let deadline = Instant::now() + GENERATION_TIMEOUT;
    let mut reply = decode(config.adapter, &text)?;
    loop {
        match reply {
            Reply::Data(encoded) => return decode_base64(&encoded),
            Reply::Fetch(url) => return fetch(client, &url),
            Reply::Pending(id) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "prediction {id} did not finish within {} s",
                        GENERATION_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(POLL_INTERVAL);
                let url = format!("{base}/predictions/{id}");
                let text = get(client, &config.api_key, &url)?;
                reply = decode(config.adapter, &text)?;
            }
        }
    }
}

/// The union of the shapes this file reads, so one parser covers three adapters.
#[derive(Deserialize)]
struct ReplyBody {
    #[serde(default)]
    data: Vec<Slot>,
    #[serde(default)]
    artifacts: Vec<Slot>,
    #[serde(default)]
    output: Option<Output>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
struct Slot {
    #[serde(default)]
    b64_json: Option<String>,
    #[serde(default)]
    base64: Option<String>,
}

/// The open-weight adapter's `output`: one URL, or a list of them.
#[derive(Deserialize)]
#[serde(untagged)]
enum Output {
    Text(String),
    List(Vec<String>),
}

impl Output {
    fn first(&self) -> Option<&str> {
        match self {
            Self::Text(url) => Some(url),
            Self::List(urls) => urls.first().map(String::as_str),
        }
    }
}

impl ReplyBody {
    /// openai's `data[].b64_json` or self-hosted's `artifacts[].base64`.
    fn first_base64(&self) -> Option<&str> {
        self.data
            .iter()
            .chain(self.artifacts.iter())
            .find_map(|image| image.b64_json.as_deref().or(image.base64.as_deref()))
    }

    /// A prediction is either finished (a URL or a `data:` URL), still running (an
    /// id to poll), or failed with the provider's own message.
    fn prediction(&self) -> Result<Reply, String> {
        match self.status.as_deref().unwrap_or("") {
            "succeeded" => {
                let picture = self
                    .output
                    .as_ref()
                    .and_then(Output::first)
                    .ok_or_else(|| {
                        "the prediction succeeded but the reply carried no output".to_string()
                    })?;
                if picture.starts_with("data:") {
                    let (_, encoded) = picture.split_once(',').ok_or_else(|| {
                        "the prediction returned a data: URL with no base64 payload".to_string()
                    })?;
                    return Ok(Reply::Data(encoded.to_string()));
                }
                Ok(Reply::Fetch(picture.to_string()))
            }
            "failed" | "canceled" => {
                let detail = self
                    .error
                    .as_ref()
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "no detail from the provider".to_string());
                let detail: String = detail.chars().take(300).collect();
                Err(format!(
                    "prediction {}: {detail}",
                    self.status.as_deref().unwrap_or("stopped")
                ))
            }
            _ => {
                let id = self.id.clone().ok_or_else(|| {
                    "the reply named no prediction id, so the job cannot be followed".to_string()
                })?;
                Ok(Reply::Pending(id))
            }
        }
    }
}

fn decode_base64(encoded: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("response is not valid base64: {error}"))
}

fn post(
    client: &reqwest::blocking::Client,
    api_key: &str,
    plan: &Prepared,
) -> Result<String, String> {
    let mut request = client.post(&plan.url).bearer_auth(api_key).json(&plan.body);
    for (name, value) in &plan.headers {
        request = request.header(*name, *value);
    }
    send(request, &plan.url)
}

fn get(client: &reqwest::blocking::Client, api_key: &str, url: &str) -> Result<String, String> {
    let request = client.get(url).bearer_auth(api_key);
    send(request, url)
}

/// One request, with the provider's own failure text kept (clipped): it is the only
/// thing that explains a 400 from an image endpoint.
fn send(request: reqwest::blocking::RequestBuilder, url: &str) -> Result<String, String> {
    let response = request.send().map_err(|error| format!("{url}: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|error| format!("{url}: read body: {error}"))?;
    if !status.is_success() {
        let detail: String = text.chars().take(600).collect();
        return Err(format!("HTTP {status} from {url}: {detail}"));
    }
    Ok(text)
}

/// Downloads the picture a prediction points at. No auth header: the URL is signed,
/// and adding a key to a storage host is a needless disclosure.
fn fetch(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<u8>, String> {
    let response = client
        .get(url)
        .send()
        .map_err(|error| format!("fetching {url}: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().unwrap_or_default();
        let detail: String = text.chars().take(600).collect();
        return Err(format!("HTTP {status} from {url}: {detail}"));
    }
    response
        .bytes()
        .map(|bytes| bytes.to_vec())
        .map_err(|error| format!("fetching {url}: {error}"))
}
