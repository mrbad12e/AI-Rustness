//! Decision data model and the `DecisionStore` abstraction.

use std::fmt;
use std::time::SystemTime;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A stable identifier for a decision. Zero-cost copyable and cheap to clone.
///
/// Serialized as the UUID string so it survives JSON round-trips without
/// depending on `uuid`'s `serde` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DecisionId(Uuid);

impl DecisionId {
    pub(crate) fn new() -> Self {
        Self(Uuid::now_v7())
    }

    /// Parse a full UUID string, as produced by `Display`.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(Self(Uuid::parse_str(s)?))
    }

    /// Render a compact, stable handle for this id.
    ///
    /// UUIDv7 puts the 48-bit millisecond timestamp first, so the leading hex
    /// characters of two decisions created in the same millisecond are identical:
    /// slicing the front gave every item added in one burst the same handle,
    /// which made `decision_ask` unusable ("ambiguous") right after a batch of
    /// asks. The trailing bits (`rand_b`) are the per-id random field, so
    /// slice from the end instead. Sixteen hex chars keep ~64 bits of entropy,
    /// which is far more than a set of pending decisions can collide on.
    pub fn short(&self) -> String {
        let s = self.0.to_string();
        let compact: String = s.chars().filter(|c| *c != '-').collect();
        compact[compact.len() - 16..].to_string()
    }
}

impl fmt::Display for DecisionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Serialize for DecisionId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for DecisionId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let uuid = Uuid::parse_str(&s).map_err(serde::de::Error::custom)?;
        Ok(Self(uuid))
    }
}

/// A single decision awaiting an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: DecisionId,
    pub owner: String,
    pub owner_label: String,
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    /// True when the user may choose several options (`multiple_ask`). The
    /// answer then lands in `answers` rather than `answer`.
    #[serde(default)]
    pub multiple: bool,
    /// Seconds since the epoch, so the 25 ms poll loop can compare against a
    /// deadline without pulling in a datetime crate.
    pub created_at: i64,
    /// The chosen option index, when the answer was one of the numbered options
    /// on a single-select decision.
    pub answer: Option<usize>,
    /// The chosen option indices on a multiple-select decision. Stays empty for
    /// a single-select decision, and for a multiple one that is still pending or
    /// was answered with free text instead.
    #[serde(default)]
    pub answers: Vec<usize>,
    /// Free-text answer supplied outside the numbered options (the "answer with
    /// your own words" escape hatch). Kept alongside `answer` so both forms
    /// coexist on the same decision.
    pub answer_text: Option<String>,
}

impl Decision {
    pub fn new(question: String, options: Vec<String>, context: String) -> Self {
        Self::owned(question, options, context, "", "")
    }

    pub fn owned(
        question: String,
        options: Vec<String>,
        context: String,
        owner: impl Into<String>,
        owner_label: impl Into<String>,
    ) -> Self {
        Self {
            id: DecisionId::new(),
            owner: owner.into(),
            owner_label: owner_label.into(),
            question,
            options,
            context,
            multiple: false,
            created_at: now_secs(),
            answer: None,
            answers: Vec::new(),
            answer_text: None,
        }
    }

    /// Mark this decision multiple-select, so the store accepts a set answer.
    pub fn with_multiple(mut self, multiple: bool) -> Self {
        self.multiple = multiple;
        self
    }

    /// True once any answer form is recorded.
    ///
    /// One predicate for the whole crate: pending/answered is decided here, not
    /// by repeating `answer.is_some() || answer_text.is_some()` at each call
    /// site, which is how a new answer form (`answers`) could be silently left
    /// out of one of them and make an answered decision look pending.
    pub fn is_answered(&self) -> bool {
        self.answer.is_some() || !self.answers.is_empty() || self.answer_text.is_some()
    }

    /// How the answer should be displayed: the chosen option(s) or the typed
    /// text. `None` while pending.
    pub fn answer_label(&self) -> Option<String> {
        if let Some(index) = self.answer {
            return self.options.get(index).cloned();
        }
        if !self.answers.is_empty() {
            let labels: Vec<String> = self
                .answers
                .iter()
                .filter_map(|index| self.options.get(*index).cloned())
                .collect();
            return Some(labels.join(", "));
        }
        self.answer_text.clone()
    }
}

/// Payload for creating a new decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDecision {
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub owner_label: String,
    /// True when several options may be chosen; the store then accepts
    /// `answer_many` and rejects a single-index `answer`.
    #[serde(default)]
    pub multiple: bool,
}

impl NewDecision {
    pub fn new(question: String, options: Vec<String>, context: String) -> Self {
        Self::owned(question, options, context, "", "")
    }

    pub fn owned(
        question: String,
        options: Vec<String>,
        context: String,
        owner: impl Into<String>,
        owner_label: impl Into<String>,
    ) -> Self {
        Self {
            question,
            options,
            context,
            owner: owner.into(),
            owner_label: owner_label.into(),
            multiple: false,
        }
    }

    /// Mark this request multiple-select.
    pub fn multiple(mut self) -> Self {
        self.multiple = true;
        self
    }
}

/// Validation limits, kept with the model so the store and the tool can agree.
pub const MAX_OPTIONS: usize = 8;
pub const MIN_OPTIONS: usize = 2;
pub const MAX_QUESTION_CHARS: usize = 500;
pub const MAX_OPTION_CHARS: usize = 200;

/// Abstraction over a decision persistence backend.
///
/// Implementations are free to store decisions however they wish (in memory,
/// SQLite, JSON files, etc.). All methods return `anyhow::Result`.
pub trait DecisionStore: Send + Sync {
    /// Ask a question with numbered options and return the stored decision.
    fn ask(&self, new: NewDecision) -> Result<Decision>;

    /// Record an answer for a decision. `index` is 0-based. Errors if the id
    /// does not exist, is already answered, the index is out of range, or the
    /// decision is multiple-select (which needs [`DecisionStore::answer_many`]).
    fn answer(&self, id: DecisionId, index: usize) -> Result<Decision>;

    /// Record several answers for a multiple-select decision. `indices` are
    /// 0-based, must be non-empty, in range, and free of duplicates. Errors if
    /// the id does not exist, is already answered, or the decision is
    /// single-select (which needs [`DecisionStore::answer`]).
    fn answer_many(&self, id: DecisionId, indices: Vec<usize>) -> Result<Decision>;

    /// Record a free-text answer for a decision. Errors if the id does not
    /// exist or is already answered; `answer` (the option index) stays `None`.
    fn answer_text(&self, id: DecisionId, text: String) -> Result<Decision>;

    /// Return the decision with the given id, or an error if it does not exist.
    fn get(&self, id: DecisionId) -> Result<Decision>;

    /// Return all decisions, newest first.
    fn list(&self) -> Vec<Decision>;

    /// Return pending (unanswered) decisions, newest first.
    fn pending(&self) -> Vec<Decision>;

    /// Aggregate counts.
    fn stats(&self) -> DecisionStats;

    /// Remove every decision, for a new session in the same process.
    fn clear(&self);

    /// Remove one decision. Errors if it does not exist.
    fn remove(&self, id: DecisionId) -> Result<()>;
}

/// Aggregate counts about the decision list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DecisionStats {
    pub total: usize,
    pub pending: usize,
    pub answered: usize,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.answer_label() {
            Some(label) if self.answer.is_some() => format!("answered: {label}"),
            Some(label) => format!("answered: \"{label}\""),
            None => "pending".to_string(),
        };
        write!(f, "{} [{}] {}", self.id.short(), state, self.question)
    }
}
