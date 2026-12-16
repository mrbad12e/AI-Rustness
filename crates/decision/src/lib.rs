//! A small decision feature for the harness.
//!
//! The `decision` crate is dependency-light: it owns the `Decision` data model,
//! a `DecisionStore` trait, plus a default in-memory implementation and a
//! process-wide `DecisionApi` with a listener that emits a JSON snapshot. It
//! knows nothing about HTTP, async runtimes, SQLite, or the UI, so the binary,
//! the TUI, and commands can all share the same types without pulling in heavy
//! dependencies.
//!
//! Layout:
//! - `decisions`: `Decision`, `DecisionId`, `NewDecision`, and the `DecisionStore`
//!   trait.
//! - `memory`: an in-memory `DecisionStore` backed by a `BTreeMap`.
//! - `api`: the process-wide `DecisionApi`, the `DecisionResponder` trait, and
//!   the `ask_and_wait` tool-side flow.

mod api;
mod decisions;
mod memory;

use serde::Serialize;

/// One decision as the UI shows it: a short handle, the question, the options,
/// and the answer when one was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionItem {
    /// The 16-char handle `decision_list` prints, so a user can act on it.
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    pub answer: Option<usize>,
    /// Chosen 0-based option indices when the decision is multiple-select.
    /// Empty for a single-select decision, and for a multiple one still pending.
    #[serde(default)]
    pub answers: Vec<usize>,
    /// Free-text answer supplied outside the numbered options, if any.
    pub answer_text: Option<String>,
    /// True when several options may be chosen (`multiple_ask`). The UI draws
    /// checkboxes instead of a plain list for these.
    #[serde(default)]
    pub multiple: bool,
    /// The session id that owns the decision; what `decision_list`/`answer_by_number` scope on.
    pub owner: String,
    /// Display name for the owner, e.g. `leader` or `explorer`.
    pub owner_label: String,
}

impl DecisionItem {
    fn from_decision(decision: &Decision) -> Self {
        Self {
            id: decision.id.short(),
            question: decision.question.clone(),
            options: decision.options.clone(),
            context: decision.context.clone(),
            answer: decision.answer,
            answers: decision.answers.clone(),
            answer_text: decision.answer_text.clone(),
            multiple: decision.multiple,
            owner: decision.owner.clone(),
            owner_label: decision.owner_label.clone(),
        }
    }
}

/// A whole pending list plus its counts, which is all the UI needs to draw a panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DecisionSnapshot {
    /// Newest first, matching `decision_list`.
    pub items: Vec<DecisionItem>,
    pub pending: usize,
    pub answered: usize,
    /// The session the UI is currently presenting. The pane draws that list
    /// first and the status line reports its progress; other owners (sub-agent
    /// runs) are shown as separate groups.
    pub main_owner: Option<String>,
}

impl DecisionSnapshot {
    /// Render as JSON for `tui::Update::Decisions`, which carries an opaque string
    /// so the UI crate stays free of `decision` and `serde` model types.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// The result of `DecisionApi::ask_and_wait`: the user answered, nothing
/// interactive was installed, or the deadline passed.
#[derive(Debug)]
pub enum Waited {
    /// The decision was answered. `index` is the chosen 0-based option index —
    /// the single pick, or the first of a set — and 0 for a text-only answer.
    /// Read `decision` for the full answer: `answer` (one), `answers` (a set), or
    /// `answer_text` (typed).
    Answered { decision: Decision, index: usize },
    /// No responder and no listener were installed: fail open immediately.
    Unavailable,
    /// The deadline passed with no answer.
    TimedOut { secs: u64 },
}

/// A decision request handed to a [`DecisionResponder`].
pub struct DecisionRequest<'a> {
    pub id: &'a str,
    pub question: &'a str,
    pub options: &'a [String],
    pub context: &'a str,
    /// True when several options may be chosen, so a front end draws checkboxes
    /// and submits a set instead of one index.
    pub multiple: bool,
}

/// A front end's answer to a [`DecisionRequest`].
///
/// One type instead of `Option<usize>`: `multiple_ask` needs several indices,
/// and a typed answer has to travel the same channel as a picked option. A
/// single `usize` could not express either, which is what kept free text and
/// multi-select out of the responder path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionReply {
    /// The user declined to choose or the input channel closed. Stop polling.
    Unavailable,
    /// The 0-based index of the single chosen option.
    One(usize),
    /// Several chosen options, 0-based. Empty is rejected by the store, so a
    /// responder that returns it gets `Waited::Unavailable` rather than an
    /// "answered" decision with nothing chosen.
    Many(Vec<usize>),
    /// An answer typed in the user's own words instead of picking options.
    Text(String),
}

/// A front end that can answer a decision on the calling thread. Returns the
/// answer, or `None` for "cannot answer here (yet)".
pub trait DecisionResponder: Send + Sync {
    fn respond(&self, request: &DecisionRequest<'_>) -> Option<DecisionReply>;
}

pub use api::DecisionApi;
pub use decisions::{
    Decision, DecisionId, DecisionStore, NewDecision, DecisionStats,
};
pub use memory::MemoryDecisionStore;

/// Process-wide decision list shared by the model's `decision_ask`/`decision_list`
/// tools and the TUI panel.
///
/// Both the executor and the UI resolve the same instance, so a decision rendered
/// by the UI is always the decision the tools mutate instead of a copy that drifts.
pub fn decision_api() -> &'static DecisionApi {
    static API: std::sync::OnceLock<DecisionApi> = std::sync::OnceLock::new();
    API.get_or_init(DecisionApi::new)
}

#[cfg(test)]
#[path = "../test/decisions/mod.rs"]
mod tests;
