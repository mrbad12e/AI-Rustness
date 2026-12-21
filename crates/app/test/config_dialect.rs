//! Tests for how a provider's wire dialect is resolved.
//!
//! The dialect decides the URL, the auth header and the message shape, so getting it
//! wrong is not a degradation: the first turn 404s, or worse, is accepted and
//! answered with a shape the decoder cannot read. These pin the two rules that make
//! it forgiving without being wrong.

use crate::config::ProviderConfig;

fn provider(provider_type: &str, base_url: &str) -> ProviderConfig {
    ProviderConfig {
        provider_type: provider_type.to_string(),
        key: "k".to_string(),
        base_url: base_url.to_string(),
    }
}

/// The field the harness wrote for *every* provider used to be the constant
/// `"openai-compatible"`, so honouring it as an explicit choice would make the URL
/// guess unreachable for exactly the credential files that already exist. This is the
/// rule that lets an existing file start speaking the right protocol without being
/// edited.
#[test]
fn a_legacy_type_still_gets_its_dialect_from_the_url() {
    assert_eq!(
        provider("openai-compatible", "https://api.anthropic.com/v1").dialect(),
        chat_protocol::Dialect::Anthropic
    );
    assert_eq!(
        provider(
            "openai-compatible",
            "https://generativelanguage.googleapis.com/v1beta"
        )
        .dialect(),
        chat_protocol::Dialect::Gemini
    );
    // …and an ordinary OpenAI-compatible endpoint stays OpenAI, which is what every
    // local server and gateway is.
    assert_eq!(
        provider("openai-compatible", "http://localhost:11434/v1").dialect(),
        chat_protocol::Dialect::OpenAi
    );
}

/// A file that *names* a dialect wins, because a user who wrote `"type": "anthropic"`
/// means it — and there are OpenAI-compatible proxies in front of Anthropic models
/// whose whole point is that the URL looks like neither vendor.
#[test]
fn an_explicit_type_wins_over_the_url() {
    assert_eq!(
        provider("anthropic", "https://my-gateway.example/v1").dialect(),
        chat_protocol::Dialect::Anthropic
    );
    assert_eq!(
        provider("gemini", "https://my-gateway.example/v1").dialect(),
        chat_protocol::Dialect::Gemini
    );
    // An OpenAI-compatible proxy in front of a Claude model speaks OpenAI, which is
    // the only reason it exists.
    assert_eq!(
        provider("openai", "https://api.anthropic.com/v1").dialect(),
        chat_protocol::Dialect::OpenAi
    );
    // A gateway on `/responses` cannot be guessed from a URL, so it has to be
    // explicit — and the spellings a user might write all resolve to it.
    for spelling in ["responses", "responses-api", "openai-responses", "codex"] {
        assert_eq!(
            provider(spelling, "https://relay.example/v1").dialect(),
            chat_protocol::Dialect::Responses,
            "{spelling}"
        );
    }
}

/// A `type` a future version might write is not an error: the file loads and the
/// session speaks the historical shape, which is the safe direction to be wrong in.
#[test]
fn an_unreadable_type_does_not_make_a_provider_unusable() {
    assert_eq!(
        provider("cohere", "http://localhost:9999/v1").dialect(),
        chat_protocol::Dialect::OpenAi
    );
    assert_eq!(
        provider("", "http://localhost:9999/v1").dialect(),
        chat_protocol::Dialect::OpenAi
    );
}

/// A credential file written before this field existed must still deserialize: the
/// struct is hand-edited JSON, and `#[serde(default)]` on the type is what keeps a
/// missing `"type"` from making the whole provider list load as empty.
#[test]
fn a_provider_entry_without_a_type_still_loads() {
    let json = r#"{"key":"sk-x","base_url":"https://api.anthropic.com/v1"}"#;
    let provider: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(provider.provider_type, "");
    // And it is resolved by URL, so an old Anthropic entry speaks Messages.
    assert_eq!(provider.dialect(), chat_protocol::Dialect::Anthropic);
}
