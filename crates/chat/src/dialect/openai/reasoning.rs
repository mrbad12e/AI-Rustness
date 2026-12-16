//! Reasoning controls vary independently of the Chat Completions transport.
use chat_protocol::ThinkingEffort;
use serde_json::{json, Value};

#[derive(Clone, Copy)]
enum Mode {
    Off,
    Default,
    Effort(ThinkingEffort),
}

impl Mode {
    fn new(thinking: bool, effort: Option<ThinkingEffort>) -> Self {
        match (thinking, effort) {
            (false, _) => Self::Off,
            (true, None) => Self::Default,
            (true, Some(level)) => Self::Effort(level),
        }
    }
}

#[derive(Debug)]
enum Adapter {
    Legacy,
    OpenAi,
    EnableThinking,
    Thinking,
    Nemotron35,
    Unsupported,
}

impl Adapter {
    fn resolve(base_url: &str, model: &str) -> Self {
        // A gateway hosting an OpenAI model need not support native `none`.
        if base_url.trim_end_matches('/') == "https://api.openai.com/v1" {
            return match model {
                "gpt-5.1" | "gpt-5.2" | "gpt-5.4" => Self::OpenAi,
                "gpt-4.1" | "gpt-4.1-mini" | "gpt-4.1-nano" | "gpt-4o" | "gpt-4o-mini" => {
                    Self::Unsupported
                }
                _ => Self::Legacy,
            };
        }

        // Match complete template IDs, not families: later releases can change
        // switches or ship separate thinking-only and instruct templates.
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
                body["chat_template_kwargs"]["thinking"] = json!(enabled);
                if let (Self::Legacy, Mode::Effort(level)) = (self, mode) {
                    body["reasoning_effort"] = json!(level);
                }
            }
            Self::OpenAi => match mode {
                Mode::Off => body["reasoning_effort"] = json!("none"),
                Mode::Default => (),
                Mode::Effort(level) => body["reasoning_effort"] = json!(level),
            },
            Self::EnableThinking | Self::Nemotron35 => {
                let kwargs = &mut body["chat_template_kwargs"];
                kwargs["enable_thinking"] = json!(enabled);
                if let (Self::Nemotron35, Mode::Effort(level)) = (self, mode) {
                    // This template has one efficient mode, not three budgets.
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

pub(crate) fn adapter_name(base_url: &str, model: &str) -> String {
    format!("{:?}", Adapter::resolve(base_url, model))
}

pub(super) fn apply(body: &mut Value, request: &super::Request<'_>) {
    Adapter::resolve(request.base_url, request.model)
        .apply(body, Mode::new(request.thinking, request.effort));
}
