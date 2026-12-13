//! Which provider wire format a session speaks.
//!
//! The harness started with one endpoint in mind — `POST {base_url}/chat/completions`
//! with OpenAI's message shapes — and that assumption was spelled at every call
//! site: the URL, the `Authorization: Bearer` header, `choices[0].message`, and the
//! `data: {...}` SSE chunks. Anthropic's Messages API and Google's
//! `generateContent` agree with none of those, and a "gateway that translates" is
//! not the same thing: translation layers drop `tool_use` blocks, `reasoning`
//! content and `usage`, which are exactly the three things this harness persists.
//!
//! So the dialect is a value, stored on the session row beside `base_url`, and the
//! wire code switches on it in one place ([`crate::Dialect::parse`] callers in
//! `chat`). It is *not* inferred at request time from the URL: a resumed session
//! must speak what it was created with, even if the user later renames an entry in
//! `~/.agents/credential/config.json` to point somewhere else.
//!
//! `OpenAi` is the default and the spelling every pre-existing row gets, which is
//! why the migration that added the column is a plain `DEFAULT 'openai'`.

/// One provider's wire format.
///
/// The variants are the shapes this harness can actually speak. Three are vendors;
/// [`Dialect::Responses`] is OpenAI's *second* shape, which exists because a growing
/// number of OpenAI-compatible gateways (and OpenAI itself) prefer or require
/// `POST {base}/responses` and answer `/chat/completions` with
/// `400 chat_completions_disabled`. It is a dialect rather than a flag on
/// [`Dialect::OpenAi`] because the URL, the body and every decoded event differ.
///
/// A provider reached through an OpenAI-compatible gateway is [`Dialect::OpenAi`]
/// or [`Dialect::Responses`] regardless of whose model answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Dialect {
    /// `POST {base}/chat/completions`, `Authorization: Bearer …`, `choices[]`.
    #[default]
    OpenAi,
    /// `POST {base}/responses`, `Authorization: Bearer …`, a flat `input` item
    /// list and named SSE events (`response.output_text.delta`, …).
    Responses,
    /// `POST {base}/messages`, `x-api-key` + `anthropic-version`, `content[]` blocks.
    Anthropic,
    /// `POST {base}/models/{model}:generateContent`, `x-goog-api-key`,
    /// `candidates[]`.
    Gemini,
}

impl Dialect {
    /// Every dialect, for a user-facing menu or a `/doctor` line.
    pub const ALL: [Dialect; 4] = [
        Dialect::OpenAi,
        Dialect::Responses,
        Dialect::Anthropic,
        Dialect::Gemini,
    ];

    /// Reads the stored (or configured) spelling.
    ///
    /// Empty and unknown values are [`Dialect::OpenAi`], not an error: the value
    /// arrives from a hand-editable JSON file and from a database column that
    /// predates it, and a typo there must not make a session unusable. Accepted
    /// spellings are the ones a user would plausibly type — `anthropic`, `claude`,
    /// `gemini`, `google`, `vertex` — because `provider_type` used to be ignored and
    /// nobody can be expected to guess a canonical form.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "claude" | "claude-api" | "messages" => Dialect::Anthropic,
            "gemini" | "google" | "vertex" | "google-ai" | "googleapis" => Dialect::Gemini,
            "responses" | "responses-api" | "openai-responses" | "codex" => Dialect::Responses,
            _ => Dialect::OpenAi,
        }
    }

    /// The canonical spelling, as stored in `sessions.dialect`.
    pub fn as_str(self) -> &'static str {
        match self {
            Dialect::OpenAi => "openai",
            Dialect::Responses => "responses",
            Dialect::Anthropic => "anthropic",
            Dialect::Gemini => "gemini",
        }
    }

    /// A name for the transcript and `/doctor`.
    pub fn label(self) -> &'static str {
        match self {
            Dialect::OpenAi => "OpenAI-compatible",
            Dialect::Responses => "OpenAI Responses API",
            Dialect::Anthropic => "Anthropic Messages",
            Dialect::Gemini => "Google Gemini",
        }
    }

    /// Whether this dialect posts tool-less one-shots to `/responses`.
    ///
    /// Only the two OpenAI shapes do; the other two have no `/responses`
    /// equivalent, so a one-shot falls back to their own chat shape rather than
    /// guessing a URL that would 404.
    pub fn has_responses_endpoint(self) -> bool {
        matches!(self, Dialect::OpenAi | Dialect::Responses)
    }

    /// The dialect to switch to when the provider says `/chat/completions` is
    /// disabled, or `None` when this dialect cannot be the one that said it.
    ///
    /// This exists because a gateway that used to serve `/chat/completions` may
    /// stop, answering `400 chat_completions_disabled` (or a `404` naming the
    /// endpoint) while `/responses` works. The alternative — a hard error the user
    /// can only escape by hand-editing `~/.agents/credential/config.json` — turns a
    /// deploy on the provider's side into a broken harness.
    pub fn after_chat_completions_disabled(self) -> Option<Self> {
        match self {
            Dialect::OpenAi => Some(Dialect::Responses),
            _ => None,
        }
    }

    /// Guesses the dialect from a provider's base URL.
    ///
    /// This exists so that adding a provider by URL is enough: the credentials file
    /// is hand-editable JSON, and requiring an explicit `"type"` before the harness
    /// will speak the right protocol turns a working endpoint into a confusing 404.
    /// An explicit `"type"` always wins ([`Self::resolve`]) — this is only the
    /// fallback — so an operator who needs to force a dialect on an
    /// OpenAI-compatible proxy is never overruled by the hostname.
    pub fn infer(base_url: &str) -> Self {
        let host = base_url.trim().to_ascii_lowercase();
        if host.contains("anthropic.com") || host.contains("claude.ai") {
            Dialect::Anthropic
        } else if host.contains("generativelanguage.googleapis.com")
            || host.contains("aiplatform.googleapis.com")
            || host.contains("googleapis.com")
        {
            Dialect::Gemini
        } else {
            Dialect::OpenAi
        }
    }

    /// The dialect a provider is configured as: the explicit `provider_type` when it
    /// names one, otherwise [`Self::infer`] from the base URL.
    ///
    /// Both inputs are passed rather than a `ProviderConfig` so this stays in the
    /// crate that owns no configuration file — `app::config::ProviderConfig::dialect`
    /// is the thin wrapper a call site uses.
    pub fn resolve(provider_type: &str, base_url: &str) -> Self {
        match provider_type.trim() {
            // No opinion: absent, or the constant this harness wrote for *every*
            // provider before the field meant anything. Only that one legacy
            // spelling falls through — a user who writes `"type": "openai"` means
            // it, because that is the escape hatch for an OpenAI-compatible proxy
            // sitting in front of a vendor whose hostname would say otherwise.
            "" | "openai-compatible" => Self::infer(base_url),
            other => Self::parse(other),
        }
    }
}

impl std::fmt::Display for Dialect {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_explicit_spellings_are_accepted() {
        assert_eq!(Dialect::parse("anthropic"), Dialect::Anthropic);
        assert_eq!(Dialect::parse("  Claude "), Dialect::Anthropic);
        assert_eq!(Dialect::parse("gemini"), Dialect::Gemini);
        assert_eq!(Dialect::parse("google"), Dialect::Gemini);
        assert_eq!(Dialect::parse("openai"), Dialect::OpenAi);
        // The Responses API is its own dialect, and the spelling a gateway's own
        // error message uses ("use /v1/responses") is accepted so a user can paste
        // it into a `type` field.
        assert_eq!(Dialect::parse("responses"), Dialect::Responses);
        assert_eq!(Dialect::parse("Responses-API"), Dialect::Responses);
        assert_eq!(Dialect::parse("openai-responses"), Dialect::Responses);
        // The historical column default, an empty value and a typo all mean the
        // shape this harness spoke before the column existed.
        assert_eq!(Dialect::parse("openai-compatible"), Dialect::OpenAi);
        assert_eq!(Dialect::parse(""), Dialect::OpenAi);
        assert_eq!(Dialect::parse("nonsense"), Dialect::OpenAi);
        assert_eq!(Dialect::default(), Dialect::OpenAi);
    }

    /// A gateway that retires `/chat/completions` must send the session to the
    /// Responses API rather than ending the turn; nothing else has a second shape
    /// to fall back to.
    #[test]
    fn only_the_chat_dialect_has_a_responses_fallback() {
        assert_eq!(
            Dialect::OpenAi.after_chat_completions_disabled(),
            Some(Dialect::Responses)
        );
        assert_eq!(
            Dialect::Responses.after_chat_completions_disabled(),
            None
        );
        assert_eq!(Dialect::Anthropic.after_chat_completions_disabled(), None);
        assert_eq!(Dialect::Gemini.after_chat_completions_disabled(), None);
        // And the endpoint knowledge used by the one-shot paths agrees.
        assert!(Dialect::OpenAi.has_responses_endpoint());
        assert!(Dialect::Responses.has_responses_endpoint());
        assert!(!Dialect::Anthropic.has_responses_endpoint());
        assert!(!Dialect::Gemini.has_responses_endpoint());
    }

    #[test]
    fn the_canonical_spelling_round_trips() {
        for dialect in Dialect::ALL {
            assert_eq!(Dialect::parse(dialect.as_str()), dialect);
        }
    }

    /// The URL guess exists so that adding a provider by URL is enough; it must not
    /// fire on an OpenAI-compatible gateway, and it must not fire on a path that
    /// merely mentions a vendor.
    #[test]
    fn the_base_url_guess_only_names_real_endpoints() {
        assert_eq!(
            Dialect::infer("https://api.anthropic.com/v1"),
            Dialect::Anthropic
        );
        assert_eq!(
            Dialect::infer("https://generativelanguage.googleapis.com/v1beta"),
            Dialect::Gemini
        );
        assert_eq!(Dialect::infer("https://api.openai.com/v1"), Dialect::OpenAi);
        assert_eq!(
            Dialect::infer("http://localhost:11434/v1"),
            Dialect::OpenAi
        );
        // An OpenAI-compatible proxy that hosts a Claude model stays OpenAI: what
        // matters is the wire format, not whose weights answer.
        assert_eq!(
            Dialect::infer("https://my-gateway.example/anthropic-compatible/v1"),
            Dialect::OpenAi
        );
    }

    /// The field the harness wrote for every provider used to be the literal
    /// `"openai-compatible"`, so treating it as explicit would make the URL guess
    /// unreachable for exactly the files that already exist.
    #[test]
    fn an_explicit_type_wins_but_the_legacy_default_does_not() {
        assert_eq!(
            Dialect::resolve("anthropic", "https://api.openai.com/v1"),
            Dialect::Anthropic
        );
        assert_eq!(
            Dialect::resolve("openai-compatible", "https://api.anthropic.com/v1"),
            Dialect::Anthropic
        );
        assert_eq!(
            Dialect::resolve("", "https://generativelanguage.googleapis.com/v1beta"),
            Dialect::Gemini
        );
        assert_eq!(
            Dialect::resolve("openai", "http://localhost:11434/v1"),
            Dialect::OpenAi
        );
        // A closed door: the dialect is the *stored* value for a resume, so an
        // unresolvable type never becomes an error.
        assert_eq!(
            Dialect::resolve("wat", "https://api.anthropic.com/v1"),
            Dialect::OpenAi
        );
    }
}