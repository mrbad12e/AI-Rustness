//! OpenAI-compatible reasoning wire shapes. Supported effort values come from
//! metadata; adapters encode the already-resolved selection without a second clamp.

use chat_protocol::ThinkingEffort;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Mode {
    Off,
    Default,
    Effort(ThinkingEffort),
}

impl Mode {
    fn new(thinking: bool, effort: Option<ThinkingEffort>) -> Self {
        match (thinking, effort) {
            (false, _) | (true, Some(ThinkingEffort::None)) => Self::Off,
            (true, None) => Self::Default,
            (true, Some(level)) => Self::Effort(level),
        }
    }
}

const CHAT_TEMPLATE: &str = "chat_template_kwargs";
const REASONING_EFFORT: &str = "reasoning_effort";

#[derive(Debug, Clone, Copy)]
enum Adapter {
    Legacy,
    OpenAi,
    EnableThinking,
    Thinking,
    Nemotron35,
    Unsupported,
}

impl Adapter {
    /// Select a wire shape, not a model's supported effort vocabulary.
    fn resolve(
        base_url: &str,
        model: &str,
        explicit: Option<chat_protocol::ReasoningAdapter>,
    ) -> Self {
        if let Some(adapter) = explicit {
            return match adapter {
                chat_protocol::ReasoningAdapter::Legacy => Self::Legacy,
                chat_protocol::ReasoningAdapter::ReasoningEffort => Self::OpenAi,
                chat_protocol::ReasoningAdapter::EnableThinking => Self::EnableThinking,
                chat_protocol::ReasoningAdapter::Thinking => Self::Thinking,
                chat_protocol::ReasoningAdapter::Nemotron => Self::Nemotron35,
                chat_protocol::ReasoningAdapter::Unsupported => Self::Unsupported,
            };
        }
        if base_url.trim_end_matches('/') == "https://api.openai.com/v1" {
            // Whether a model accepts named effort is metadata, not a model-name
            // list. The native wire shape remains useful for every model: with no
            // configured effort the request uses the provider's default.
            return Self::OpenAi;
        }
        let host = base_url.to_ascii_lowercase();
        if host.contains("deepseek") {
            return Self::Thinking;
        }
        if host.contains("nvidia") {
            return Self::Nemotron35;
        }
        // Template selection is protocol knowledge, independent of effort metadata.
        match model.to_ascii_lowercase().as_str() {
            "nvidia/nemotron-3.5-super-vl-120b-a12b"
            | "nemotron-3.5-super-vl-120b-a12b"
            | "nvidia/nvidia-nemotron-3.5-super-vl-120b-a12b-bf16"
            | "nvidia/nvidia-nemotron-3.5-super-vl-120b-a12b-nvfp4" => Self::Nemotron35,
            "qwen/qwen3-0.6b"
            | "qwen/qwen3-1.7b"
            | "qwen/qwen3-4b"
            | "qwen/qwen3-8b"
            | "qwen/qwen3-14b"
            | "qwen/qwen3-32b"
            | "qwen/qwen3-30b-a3b"
            | "qwen/qwen3-235b-a22b" => Self::EnableThinking,
            "deepseek-ai/deepseek-v3.1" => Self::Thinking,
            _ => Self::Legacy,
        }
    }

    fn apply(self, body: &mut Value, mode: Mode) {
        let enabled = !matches!(mode, Mode::Off);
        match self {
            Self::Legacy | Self::Thinking => {
                body[CHAT_TEMPLATE]["thinking"] = json!(enabled);
                if let Mode::Effort(level) = mode {
                    body[REASONING_EFFORT] = json!(level);
                }
            }
            Self::OpenAi => match mode {
                Mode::Off => body[REASONING_EFFORT] = json!("none"),
                Mode::Default => (),
                Mode::Effort(level) => body[REASONING_EFFORT] = json!(level),
            },
            Self::EnableThinking | Self::Nemotron35 => {
                let kwargs = &mut body[CHAT_TEMPLATE];
                kwargs["enable_thinking"] = json!(enabled);
                if let (Self::Nemotron35, Mode::Effort(level)) = (self, mode) {
                    kwargs["medium_effort"] = json!(matches!(
                        level,
                        ThinkingEffort::Low | ThinkingEffort::Medium
                    ));
                }
            }
            Self::Unsupported => (),
        }
    }
}

pub(crate) fn adapter_name(
    base_url: &str,
    model: &str,
    explicit: Option<chat_protocol::ReasoningAdapter>,
) -> String {
    format!("{:?}", Adapter::resolve(base_url, model, explicit))
}

pub(super) fn apply(body: &mut Value, request: &super::Request<'_>) {
    let adapter = Adapter::resolve(request.base_url, request.model, request.reasoning_adapter);
    adapter.apply(body, Mode::new(request.thinking, request.effort));
}

#[cfg(test)]
#[path = "../../../test/reasoning_adapter.rs"]
mod tests;
