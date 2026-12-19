//! Reasoning controls vary independently of the Chat Completions transport.
//!
//! Every adapter declares what it can actually do: which top-level body keys it
//! may write and what the wire receives for each canonical effort level.
//! [`Adapter::apply`] writes only from that declaration, and the tests assert the
//! declaration is not exceeded, so an adapter cannot quietly send a field its
//! provider rejects.

use chat_protocol::{EffortSupport, ThinkingEffort};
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
            (false, _) => Self::Off,
            // `none` is a level only on paper: it asks for no reasoning, which
            // is what Off means, so every adapter spells it the off way rather
            // than sending an effort alongside an enabled switch.
            (true, Some(ThinkingEffort::None)) => Self::Off,
            (true, None) => Self::Default,
            (true, Some(level)) => Self::Effort(level),
        }
    }
}

/// What one adapter can write, declared once.
#[derive(Debug, Clone, Copy)]
struct Controls {
    /// Top-level body keys this adapter may touch. Read only by the invariant
    /// test, which asserts the planned body contains none outside this list:
    /// the field documents the contract, the test enforces it.
    #[cfg_attr(not(test), allow(dead_code))]
    keys: &'static [&'static str],
    /// What the wire receives for each canonical level. `SWITCH_ONLY` means
    /// this adapter has no effort control at all.
    levels: EffortSupport,
}

impl Controls {
    const CHAT_TEMPLATE: &'static str = "chat_template_kwargs";
    const REASONING_EFFORT: &'static str = "reasoning_effort";

    /// Every level is forwarded unchanged: the wire owns the vocabulary.
    fn verbatim(keys: &'static [&'static str]) -> Self {
        Self {
            keys,
            levels: EffortSupport::EVERY,
        }
    }

    /// A switch and nothing else: no effort is ever sent.
    fn switch_only(keys: &'static [&'static str]) -> Self {
        Self {
            keys,
            levels: EffortSupport::SWITCH_ONLY,
        }
    }

    /// Only `supported` are distinct; anything else rounds to the nearest one,
    /// and a tie goes to the cheaper level (the list is cheapest first).
    fn nearest(keys: &'static [&'static str], supported: &'static [ThinkingEffort]) -> Self {
        Self {
            keys,
            levels: EffortSupport::of(supported),
        }
    }

    /// The level the wire receives for `level`, if any.
    fn round(&self, level: ThinkingEffort) -> Option<ThinkingEffort> {
        self.levels.round(level)
    }
}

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
    /// Which OpenAI-compatible reasoning adapter to use. When absent, the
    /// adapter is inferred from endpoint and model. When present, the explicit
    /// selection always wins (including for native OpenAI endpoints).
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
        // The native host is recognised by its URL, not by a list of model
        // names: a list is stale the day the next model ships, and its failure
        // mode is a `chat_template_kwargs` field the API does not understand.
        if base_url.trim_end_matches('/') == "https://api.openai.com/v1" {
            return match model.to_ascii_lowercase().as_str() {
                // Non-reasoning models: any reasoning field is a 400.
                "gpt-4.1" | "gpt-4.1-mini" | "gpt-4.1-nano" | "gpt-4o" | "gpt-4o-mini" => {
                    Self::Unsupported
                }
                // Everything else on the native host speaks `reasoning_effort`;
                // a model that does not accept one rejects it with a 400 naming
                // the field, which is a better failure than silently sending
                // the legacy template switch.
                _ => Self::OpenAi,
            };
        }
        // A host that names itself is the adapter it names, whatever the model
        // is called: an OpenAI-compatible relay in front of DeepSeek keeps
        // DeepSeek's vocabulary, and one in front of a Nemotron model keeps the
        // template switch. Without this, every non-OpenAI endpoint fell into
        // `Legacy` and a `max` request was forwarded to an API that has no such
        // level.
        let host = base_url.to_ascii_lowercase();
        if host.contains("deepseek") {
            return Self::Thinking;
        }
        if host.contains("nvidia") {
            return Self::Nemotron35;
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

    /// What this adapter may write. One place to change when a provider ships a
    /// new control, and the source the tests check against.
    fn controls(self) -> Controls {
        match self {
            // A relay that understands the OpenAI template switches. The effort
            // is forwarded unchanged because the relay decides what it means.
            Self::Legacy => {
                Controls::verbatim(&[Controls::CHAT_TEMPLATE, Controls::REASONING_EFFORT])
            }
            // The native API: effort only, no template kwargs.
            Self::OpenAi => Controls::verbatim(&[Controls::REASONING_EFFORT]),
            // Templates with a switch and nothing else. The command reports that
            // named effort levels do not alter the request for these models.
            Self::EnableThinking => Controls::switch_only(&[Controls::CHAT_TEMPLATE]),
            // DeepSeek documents `low`, `high` and `max`; anything between
            // rounds to the nearest of those, so `medium` becomes `high` and
            // `xhigh` stays `high` rather than being sent as a level the API
            // does not have.
            Self::Thinking => Controls::nearest(
                &[Controls::CHAT_TEMPLATE, Controls::REASONING_EFFORT],
                &[
                    ThinkingEffort::Low,
                    ThinkingEffort::High,
                    ThinkingEffort::Max,
                ],
            ),
            // One efficient flag, not a range: low and medium set it, high and
            // above clear it.
            Self::Nemotron35 => Controls::nearest(
                &[Controls::CHAT_TEMPLATE],
                &[
                    ThinkingEffort::Low,
                    ThinkingEffort::Medium,
                    ThinkingEffort::High,
                ],
            ),
            Self::Unsupported => Controls {
                keys: &[],
                levels: EffortSupport::NONE,
            },
        }
    }

    fn apply(self, body: &mut Value, mode: Mode) {
        let controls = self.controls();
        let enabled = !matches!(mode, Mode::Off);
        let level = match mode {
            Mode::Effort(level) => controls.round(level),
            _ => None,
        };
        match self {
            Self::Legacy | Self::Thinking => {
                body[Controls::CHAT_TEMPLATE]["thinking"] = json!(enabled);
                if let Some(level) = level {
                    body[Controls::REASONING_EFFORT] = json!(level);
                }
            }
            Self::OpenAi => match mode {
                Mode::Off => body[Controls::REASONING_EFFORT] = json!("none"),
                Mode::Default => (),
                Mode::Effort(_) => {
                    if let Some(level) = level {
                        body[Controls::REASONING_EFFORT] = json!(level);
                    }
                }
            },
            Self::EnableThinking | Self::Nemotron35 => {
                let kwargs = &mut body[Controls::CHAT_TEMPLATE];
                kwargs["enable_thinking"] = json!(enabled);
                if let (Self::Nemotron35, Some(level)) = (self, level) {
                    // The flag is "the efficient mode", so only the levels at or
                    // below medium set it. Off says nothing about it: the
                    // template ignores the flag while thinking is disabled.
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

/// The effort levels this endpoint accepts, for a status line that has to say
/// what was actually sent.
pub(crate) fn effort_support(
    base_url: &str,
    model: &str,
    explicit: Option<chat_protocol::ReasoningAdapter>,
) -> EffortSupport {
    Adapter::resolve(base_url, model, explicit)
        .controls()
        .levels
}

pub(super) fn apply(body: &mut Value, request: &super::Request<'_>) {
    let adapter = Adapter::resolve(request.base_url, request.model, request.reasoning_adapter);
    adapter.apply(body, Mode::new(request.thinking, request.effort));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    /// Every adapter, so a new one cannot skip the checks below.
    const ALL: [Adapter; 6] = [
        Adapter::Legacy,
        Adapter::OpenAi,
        Adapter::EnableThinking,
        Adapter::Thinking,
        Adapter::Nemotron35,
        Adapter::Unsupported,
    ];

    /// The point of the table: for every adapter, switch and level, nothing
    /// outside the declared keys ever appears in the body.
    #[test]
    fn adapters_write_only_their_declared_keys() {
        for adapter in ALL {
            let controls = adapter.controls();
            for thinking in [true, false] {
                for effort in std::iter::once(None).chain(ThinkingEffort::ALL.map(Some)) {
                    let mut value = Value::Object(Map::new());
                    adapter.apply(&mut value, Mode::new(thinking, effort));
                    for key in value.as_object().unwrap().keys() {
                        assert!(
                            controls.keys.contains(&key.as_str()),
                            "{adapter:?} wrote undeclared key {key} for {effort:?}"
                        );
                    }
                }
            }
        }
    }

    /// A provider is never sent a level its table does not list, for every
    /// canonical level: the table is the whole vocabulary, so this is what stops
    /// `xhigh` reaching DeepSeek or `max` reaching a template that has three.
    #[test]
    fn every_level_rounds_onto_the_declared_set() {
        for adapter in ALL {
            let controls = adapter.controls();
            for level in ThinkingEffort::ALL {
                if let Some(sent) = controls.round(level) {
                    assert!(
                        controls.levels.levels().contains(&sent),
                        "{adapter:?} would send {sent} for {level}, which it does not accept"
                    );
                }
            }
        }
    }

    #[test]
    fn levels_round_onto_the_declared_set() {
        // DeepSeek accepts low/high/max; anything else is the nearest of those,
        // and a tie goes down.
        let deepseek = Adapter::Thinking.controls();
        assert_eq!(
            deepseek.round(ThinkingEffort::Medium),
            Some(ThinkingEffort::Low)
        );
        assert_eq!(
            deepseek.round(ThinkingEffort::Xhigh),
            Some(ThinkingEffort::High)
        );
        assert_eq!(
            deepseek.round(ThinkingEffort::Minimal),
            Some(ThinkingEffort::Low)
        );
        assert_eq!(
            deepseek.round(ThinkingEffort::Max),
            Some(ThinkingEffort::Max)
        );
        // Nemotron has three levels; the nearest wins, ties to the cheaper one.
        let nemotron = Adapter::Nemotron35.controls();
        assert_eq!(
            nemotron.round(ThinkingEffort::Low),
            Some(ThinkingEffort::Low)
        );
        assert_eq!(
            nemotron.round(ThinkingEffort::Max),
            Some(ThinkingEffort::High)
        );
        assert_eq!(
            nemotron.round(ThinkingEffort::None),
            Some(ThinkingEffort::Low)
        );
        // A switch-only adapter has no levels to round onto.
        assert_eq!(
            Adapter::EnableThinking
                .controls()
                .round(ThinkingEffort::High),
            None
        );
    }

    #[test]
    fn the_native_host_is_recognised_by_url_not_model_list() {
        const NATIVE: &str = "https://api.openai.com/v1";
        // A model the old exact list never named still gets the native shape.
        let controls = Adapter::resolve(NATIVE, "gpt-6.3-astra", None).controls();
        assert!(controls.keys.contains(&Controls::REASONING_EFFORT));
        assert!(!controls.keys.contains(&Controls::CHAT_TEMPLATE));
        // A non-reasoning model stays unsupported.
        assert!(
            Adapter::resolve(NATIVE, "gpt-4o", None)
                .controls()
                .keys
                .is_empty()
        );
        // An explicit provider adapter overrides native host inference.
        let explicit = Adapter::resolve(
            NATIVE,
            "gpt-6.3-astra",
            Some(chat_protocol::ReasoningAdapter::EnableThinking),
        );
        assert_eq!(explicit.controls().keys, &[Controls::CHAT_TEMPLATE]);
        // A proxy keeps the legacy shape whatever the model is called.
        let proxy = Adapter::resolve("http://localhost:8000/v1", "gpt-6.3-astra", None).controls();
        assert!(proxy.keys.contains(&Controls::CHAT_TEMPLATE));
    }

    /// An OpenAI-compatible relay keeps the vocabulary of the provider behind
    /// it: a DeepSeek endpoint is never offered `xhigh`, and an NVIDIA one is
    /// never offered `max`.
    #[test]
    fn the_host_decides_the_vocabulary() {
        let deepseek = Adapter::resolve("https://api.deepseek.com/v1", "anything", None);
        assert!(matches!(deepseek, Adapter::Thinking));
        assert_eq!(
            deepseek.controls().round(ThinkingEffort::Xhigh),
            Some(ThinkingEffort::High)
        );
        let nvidia = Adapter::resolve("https://integrate.api.nvidia.com/v1", "anything", None);
        assert!(matches!(nvidia, Adapter::Nemotron35));
        assert_eq!(
            nvidia.controls().round(ThinkingEffort::Max),
            Some(ThinkingEffort::High)
        );
    }
}
