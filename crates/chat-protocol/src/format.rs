//! Structured output: the shape a machine-readable reply must have.
//!
//! One schema, three spellings. That is the whole reason this type exists: the
//! harness asks for a *schema*, and each dialect says so in its own dialect —
//! OpenAI's `response_format` (and the Responses API's `text.format`), Anthropic's
//! `output_config.format`, and Gemini's `generationConfig.responseMimeType` plus
//! `responseSchema`. A caller that reached for one of those request fields directly
//! would work on exactly one provider, which is the mistake the dialect seam exists
//! to prevent.
//!
//! ## Why a schema is required
//!
//! There is deliberately no "JSON mode without a schema". OpenAI spells it
//! (`{"type": "json_object"}`) and Gemini spells it (`responseMimeType` alone), but
//! **Anthropic has no such mode at all**: its structured output is always
//! `output_config.format` with a `json_schema`, so a schema-less request would have
//! to be silently dropped for one provider. A feature that quietly does nothing on
//! one of three endpoints is worse than one that asks for the schema, and the schema
//! is the stronger guarantee anyway — "valid JSON" is not "the object the parser
//! wants".
//!
//! ## What is *not* here
//!
//! The schema is not validated against the provider's supported subset. The three
//! providers disagree about JSON Schema in ways that fail loudly rather than
//! quietly (see `crates/chat/src/dialect/{gemini,anthropic}.rs`), so a schema this
//! harness emits is translated — Gemini's vocabulary gets the capitalised type
//! names and loses `additionalProperties` — and a provider that rejects a keyword
//! says so in its 400, which is surfaced rather than swallowed.

use serde_json::Value;

/// A JSON Schema a reply must conform to, named the way OpenAI requires.
///
/// `name` matters to one provider only (OpenAI requires a name for a
/// `json_schema` response format, and a missing one is an error rather than a
/// default), but it is carried everywhere so a caller writes the format once.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseFormat {
    name: String,
    schema: Value,
    strict: bool,
}

/// The longest name OpenAI accepts for a response format.
///
/// Clamped rather than refused: a name is a label, and a caller with a descriptive
/// one should not get an opaque 400 for it. `[a-zA-Z0-9_-]` is the documented
/// alphabet, so anything else is folded to `-`.
const MAX_NAME_CHARS: usize = 64;

impl ResponseFormat {
    /// A format the provider is asked to *enforce*.
    ///
    /// `strict` is OpenAI's guarantee that the reply validates against the schema
    /// (and its cost: every property must be listed in `required`, with
    /// `additionalProperties: false`, so a schema with genuinely optional fields
    /// cannot use it — see [`ResponseFormat::lenient`]).
    pub fn new(name: impl Into<String>, schema: Value) -> Self {
        Self {
            name: sanitized_name(&name.into()),
            schema,
            strict: true,
        }
    }

    /// A format the provider is asked to *aim* at.
    ///
    /// OpenAI's `strict: false`, which accepts a schema with optional properties
    /// but only guides the model instead of constraining it. It exists because a
    /// schema whose fields really are optional (a verdict that carries a `reason`
    /// only when it discards) is otherwise unusable under strict mode, and an
    /// all-required schema forces a model to invent values for fields that do not
    /// apply.
    pub fn lenient(name: impl Into<String>, schema: Value) -> Self {
        Self {
            strict: false,
            ..Self::new(name, schema)
        }
    }

    /// The name OpenAI requires; safe to send as-is.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The JSON Schema, in plain JSON Schema vocabulary.
    ///
    /// Dialects translate from here; a caller never sees the provider's spelling.
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// Whether the reply is *guaranteed* to match, or merely guided towards it.
    pub fn is_strict(&self) -> bool {
        self.strict
    }

    /// A stable key for the request cache.
    ///
    /// Without it a schema-carrying request and a plain one with the same model and
    /// messages would share a cache entry, and `complete` would hand back prose
    /// where JSON was asked for.
    pub fn cache_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.name,
            self.strict,
            serde_json::to_string(&self.schema).unwrap_or_default()
        )
    }
}

/// A name in the alphabet OpenAI accepts, truncated to its limit.
fn sanitized_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(MAX_NAME_CHARS)
        .collect();
    if out.is_empty() {
        out.push_str("output");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_name_is_made_safe_for_the_one_provider_that_requires_it() {
        assert_eq!(
            ResponseFormat::new("dream verdicts!", json!({})).name(),
            "dream-verdicts-"
        );
        assert_eq!(ResponseFormat::new("", json!({})).name(), "output");
        let long = ResponseFormat::new("a".repeat(200), json!({}));
        assert_eq!(long.name().len(), MAX_NAME_CHARS);
        // Nothing that would need escaping survives, so the name cannot make a
        // provider reject an otherwise valid request.
        assert!(
            long.name()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
    }

    /// The cache key covers the schema: a schema-carrying request must never be
    /// served an entry cached for the plain one, which would hand prose to a parser
    /// expecting JSON.
    #[test]
    fn the_cache_key_covers_the_schema_and_the_strictness() {
        let schema = json!({"type": "object"});
        let other = json!({"type": "array"});
        let strict = ResponseFormat::new("verdicts", schema.clone());
        assert_ne!(
            strict.cache_key(),
            ResponseFormat::new("verdicts", other).cache_key()
        );
        assert_ne!(
            strict.cache_key(),
            ResponseFormat::lenient("verdicts", schema.clone()).cache_key()
        );
        assert_ne!(
            strict.cache_key(),
            ResponseFormat::new("plan", schema).cache_key()
        );
        assert_eq!(
            strict.cache_key(),
            ResponseFormat::new("verdicts", json!({"type": "object"})).cache_key()
        );
    }

    #[test]
    fn lenient_is_the_same_format_without_the_guarantee() {
        let schema = json!({"type": "object", "properties": {}, "required": []});
        let lenient = ResponseFormat::lenient("x", schema.clone());
        assert!(!lenient.is_strict());
        assert_eq!(lenient.schema(), &schema);
        assert!(ResponseFormat::new("x", schema).is_strict());
    }
}
