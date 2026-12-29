//! Structured reply format shared across provider dialects.
//!
//! The schema is required because Anthropic has no schema-less JSON mode. Dialects
//! translate the schema and surface provider errors for unsupported keywords.

use serde_json::Value;

/// A JSON Schema a reply must conform to, named the way OpenAI requires.
///
/// Only OpenAI needs `name` (it errors rather than defaulting), but it is carried
/// everywhere so a caller writes the format once.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseFormat {
    name: String,
    schema: Value,
    strict: bool,
}

/// The longest name OpenAI accepts for a response format. Clamped rather than
/// refused, so a descriptive name does not earn an opaque 400.
const MAX_NAME_CHARS: usize = 64;

impl ResponseFormat {
    /// A format the provider is asked to *enforce*.
    ///
    /// OpenAI's `strict` costs the schema every optional field: all properties must
    /// be `required` with `additionalProperties: false`, so a schema with genuinely
    /// optional fields needs [`ResponseFormat::lenient`].
    pub fn new(name: impl Into<String>, schema: Value) -> Self {
        Self {
            name: sanitized_name(&name.into()),
            schema,
            strict: true,
        }
    }

    /// A format the provider is asked to *aim* at: OpenAI's `strict: false`, which
    /// accepts optional properties but only guides the model. Without it a schema
    /// whose fields really are optional (a `reason` carried only when a verdict
    /// discards) is unusable, and an all-required schema makes the model invent
    /// values for fields that do not apply.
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

    /// The JSON Schema in plain vocabulary; dialects translate from here.
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// Whether the reply is *guaranteed* to match, or merely guided towards it.
    pub fn is_strict(&self) -> bool {
        self.strict
    }

    /// A stable key for the request cache. Without it, a schema-carrying request
    /// and a plain one would share a cache entry, and `complete` would hand back
    /// prose where JSON was asked for.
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
        // Sanitized names contain only accepted characters.
        assert!(
            long.name()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
    }

    /// Cache key includes format name, schema, and strictness.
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
