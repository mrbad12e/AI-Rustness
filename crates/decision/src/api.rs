//! Shared decision API for tools and front ends, with snapshots after mutations.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::decisions::{Decision, DecisionId, DecisionStats, DecisionStore, NewDecision};
use crate::memory::MemoryDecisionStore;
use crate::{
    DecisionItem, DecisionReply, DecisionRequest, DecisionResponder, DecisionSnapshot, Waited,
};
use anyhow::Result;

/// Cloneable handle over an in-memory decision store.
#[derive(Clone, Default)]
pub struct DecisionApi {
    store: Arc<MemoryDecisionStore>,
    /// Called with a fresh snapshot after each successful mutation.
    listener: Arc<Mutex<Option<Arc<dyn Fn(DecisionSnapshot) + Send + Sync>>>>,
    /// Session currently shown by the UI.
    ui_owner: Arc<Mutex<Option<String>>>,
    /// Answers decisions on the calling thread during `ask_and_wait`.
    responder: Arc<Mutex<Option<Arc<dyn DecisionResponder + Send + Sync>>>>,
}
impl DecisionApi {
    pub fn new() -> Self {
        Self {
            store: Arc::new(MemoryDecisionStore::new()),
            listener: Arc::new(Mutex::new(None)),
            ui_owner: Arc::new(Mutex::new(None)),
            responder: Arc::new(Mutex::new(None)),
        }
    }

    /// Set the session owner shown by the UI.
    pub fn set_ui_owner(&self, owner: Option<String>) {
        *self.ui_owner.lock().unwrap_or_else(|e| e.into_inner()) = owner;
    }

    /// Register a callback receiving the complete list after each mutation.
    pub fn set_listener(&self, listener: Option<Arc<dyn Fn(DecisionSnapshot) + Send + Sync>>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = listener;
    }

    /// Install a calling-thread responder. `None` removes it; without a responder
    /// or listener, `ask_and_wait` returns `Waited::Unavailable` immediately.
    pub fn set_responder(&self, responder: Option<Arc<dyn DecisionResponder + Send + Sync>>) {
        *self.responder.lock().unwrap_or_else(|e| e.into_inner()) = responder;
    }

    /// Whether a human or front end can answer right now: a responder is
    /// installed, or a listener is watching the snapshot.
    pub fn is_interactive(&self) -> bool {
        self.responder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
            || self
                .listener
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    fn emit(&self) {
        // Cloned out before calling it, so a listener that reads the list back
        // cannot deadlock on this lock.
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(listener) = listener {
            listener(self.snapshot());
        }
    }

    /// Add a decision owned by `owner` (a session id) and labelled `label`.
    pub fn ask_owned(
        &self,
        question: String,
        options: Vec<String>,
        context: String,
        owner: impl Into<String>,
        label: impl Into<String>,
    ) -> Result<Decision> {
        self.ask_owned_multi(question, options, context, owner, label, false)
    }

    /// Like [`DecisionApi::ask_owned`], but `multiple` allows a set answer, so a
    /// front end draws checkboxes and `answer_many` is accepted.
    pub fn ask_owned_multi(
        &self,
        question: String,
        options: Vec<String>,
        context: String,
        owner: impl Into<String>,
        label: impl Into<String>,
        multiple: bool,
    ) -> Result<Decision> {
        let new = NewDecision::owned(question, options, context, owner.into(), label.into());
        let new = if multiple { new.multiple() } else { new };
        let decision = self.store.ask(new)?;
        self.emit();
        Ok(decision)
    }

    pub fn ask(&self, question: String, options: Vec<String>, context: String) -> Result<Decision> {
        self.ask_owned(question, options, context, "", "")
    }

    /// Record an answer for `id` at the 0-based `index`.
    pub fn answer(&self, id: DecisionId, index: usize) -> Result<Decision> {
        self.answer_many(id, vec![index])
    }

    /// Record a multiple-select answer for `id`: the 0-based `indices` chosen.
    /// Errors if the decision is single-select, the list is empty or has a
    /// duplicate, or an index is out of range.
    pub fn answer_many(&self, id: DecisionId, indices: Vec<usize>) -> Result<Decision> {
        let decision = self.store.answer_many(id, indices)?;
        self.emit();
        Ok(decision)
    }

    /// Record a free-text answer for `id`. Errors if the id does not exist or is
    /// already answered; `answer` (the option index) stays `None`.
    pub fn answer_with_text(&self, id: DecisionId, text: String) -> Result<Decision> {
        let decision = self.store.answer_text(id, text)?;
        self.emit();
        Ok(decision)
    }

    /// Answer the UI owner's newest pending decision with its 1-based option
    /// number.
    pub fn answer_by_number(&self, n: usize) -> Result<Decision> {
        let decision = self
            .newest_pending()?
            .ok_or_else(|| anyhow::anyhow!("nothing is pending; there is no decision to answer"))?;
        if n == 0 {
            return Err(anyhow::anyhow!(
                "/decide takes 1..={}; '{}' is not an option number",
                decision.options.len(),
                n
            ));
        }
        if n > decision.options.len() {
            return Err(anyhow::anyhow!(
                "'{}' has {} option(s), so {} is out of range",
                decision.id.short(),
                decision.options.len(),
                n
            ));
        }
        self.answer(decision.id, n - 1)
    }

    /// The newest pending decision for the UI's owner, if any.
    pub fn newest_pending(&self) -> Result<Option<Decision>> {
        let owner = self
            .ui_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Ok(self
            .store
            .pending()
            .into_iter()
            .find(|decision| match &owner {
                None => true,
                Some(o) => decision.owner == *o,
            }))
    }

    /// The 1-based number `decision_ask` prints next to each option, and that
    /// `/decide <n>` accepts.
    pub fn option_labels(decision: &Decision) -> Vec<String> {
        decision
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| format!("{}. {}", index + 1, option))
            .collect()
    }

    pub fn get(&self, id: DecisionId) -> Result<Decision> {
        self.store.get(id)
    }

    /// List decisions, optionally restricted to one owner.
    pub fn list_for(&self, owner: Option<&str>) -> Vec<Decision> {
        self.store
            .list()
            .into_iter()
            .filter(|decision| match owner {
                None => true,
                Some(o) => decision.owner == o,
            })
            .collect()
    }

    /// List every owner's decisions.
    pub fn list(&self) -> Vec<Decision> {
        self.store.list()
    }

    /// Aggregate counts, optionally restricted to one owner. Any answer form
    /// (option, set, or free text) counts as answered.
    pub fn stats_for(&self, owner: Option<&str>) -> DecisionStats {
        if owner.is_none() {
            return self.store.stats();
        }
        let mut stats = DecisionStats::default();
        for decision in self.list_for(owner) {
            stats.total += 1;
            if decision.is_answered() {
                stats.answered += 1;
            } else {
                stats.pending += 1;
            }
        }
        stats
    }

    pub fn stats(&self) -> DecisionStats {
        self.store.stats()
    }

    /// The current list, ready to hand to the UI.
    pub fn snapshot_json(&self) -> String {
        self.snapshot().to_json()
    }

    pub fn snapshot(&self) -> DecisionSnapshot {
        DecisionSnapshot {
            items: self
                .store
                .pending()
                .iter()
                .map(|decision| DecisionItem::from_decision(decision))
                .collect(),
            pending: self.store.stats().pending,
            answered: self.store.stats().answered,
            main_owner: self
                .ui_owner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    /// Resolve a full UUID, or a prefix of it or of the short handle, to one id.
    /// Errors explain what to try next.
    pub fn resolve(&self, raw: &str) -> Result<DecisionId> {
        self.resolve_for(None, raw)
    }

    /// Like [`DecisionApi::resolve`], but only considers decisions owned by
    /// `owner`: a sub-agent must not answer the leader's decision by guessing a
    /// handle.
    pub fn resolve_for(&self, owner: Option<&str>, raw: &str) -> Result<DecisionId> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(anyhow::anyhow!(
                "empty decision id; run decision_list to see the current ids"
            ));
        }
        if let Ok(id) = DecisionId::parse(raw) {
            // A full id is owner-checked too: scoping only the prefix search
            // would leave "paste a sibling's full id" wide open.
            if let Some(owner) = owner {
                let decision = self.store.get(id)?;
                if decision.owner != owner {
                    return Err(anyhow::anyhow!(
                        "decision {} belongs to another session; run decision_list to see this session's ids",
                        id.short()
                    ));
                }
            }
            return Ok(id);
        }
        let matches: Vec<Decision> = self
            .list_for(owner)
            .into_iter()
            .filter(|decision| {
                // A prefix of either the displayed handle or the full UUID.
                decision.id.short().starts_with(raw) || decision.id.to_string().starts_with(raw)
            })
            .collect();
        match matches.len() {
            1 => Ok(matches[0].id),
            0 => Err(anyhow::anyhow!(
                "no decision matches id '{raw}'; run decision_list to see the current ids"
            )),
            _ => {
                let candidates: Vec<String> = matches
                    .iter()
                    .map(|decision| format!("{} ({})", decision.id.short(), decision.question))
                    .collect();
                Err(anyhow::anyhow!(
                    "id '{raw}' is ambiguous ({} decisions match): {}; use more characters or the full id",
                    matches.len(),
                    candidates.join(", ")
                ))
            }
        }
    }

    /// Remove every decision, so a previous session's decisions cannot linger in
    /// the pane when the UI starts or switches sessions.
    pub fn clear(&self) {
        self.store.clear();
        self.emit();
    }

    /// Remove one decision, used by `/new` cleanup. Errors if it does not exist.
    pub fn remove(&self, id: DecisionId) -> Result<()> {
        self.store.remove(id)?;
        self.emit();
        Ok(())
    }

    /// Store and emit a decision, then poll the responder and stored answer every
    /// 25 ms. Returns immediately when no responder or listener is available.
    pub fn ask_and_wait(
        &self,
        question: String,
        options: Vec<String>,
        context: String,
        owner: impl Into<String>,
        label: impl Into<String>,
        timeout: Duration,
    ) -> Waited {
        self.ask_and_wait_multi(question, options, context, owner, label, timeout, false)
    }

    /// [`DecisionApi::ask_and_wait`] with `multiple` selecting the answer form:
    /// checkboxes instead of one option. Free text still works and either the ticks
    /// or the text is submitted, never both. `None` for `timeout` waits forever.
    #[allow(clippy::too_many_arguments)]
    pub fn ask_and_wait_multi(
        &self,
        question: String,
        options: Vec<String>,
        context: String,
        owner: impl Into<String>,
        label: impl Into<String>,
        timeout: impl Into<Option<Duration>>,
        multiple: bool,
    ) -> Waited {
        let decision = match self.ask_owned_multi(
            question.clone(),
            options.clone(),
            context.clone(),
            owner.into(),
            label.into(),
            multiple,
        ) {
            Ok(decision) => decision,
            Err(_) => return Waited::Unavailable,
        };

        let responder = self
            .responder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let timeout = timeout.into();
        let started = Instant::now();
        let request = DecisionRequest {
            id: &decision.id.to_string(),
            question: &question,
            options: &options,
            context: &context,
            multiple,
        };
        loop {
            if let Ok(current) = self.store.get(decision.id)
                && current.is_answered()
            {
                return Waited::Answered {
                    decision: current,
                    index: 0,
                };
            }

            // A listener-only wait also ends if the listener goes away.
            if responder.is_none() && !self.is_interactive() {
                return Waited::Unavailable;
            }
            if let Some(responder) = &responder
                && let Some(reply) = responder.respond(&request)
            {
                let indices: Vec<usize> = match &reply {
                    DecisionReply::One(index) => vec![*index],
                    DecisionReply::Many(indices) => indices.clone(),
                    DecisionReply::Text(_) | DecisionReply::Unavailable => Vec::new(),
                };
                if indices.iter().any(|index| *index >= options.len()) {
                    return Waited::Unavailable;
                }
                let recorded = match reply {
                    DecisionReply::Unavailable => return Waited::Unavailable,
                    DecisionReply::One(index) => self.answer(decision.id, index),
                    DecisionReply::Many(indices) => self.answer_many(decision.id, indices),
                    DecisionReply::Text(text) => self.answer_with_text(decision.id, text),
                };
                match recorded {
                    Ok(decided) => {
                        return Waited::Answered {
                            decision: decided,
                            index: 0,
                        };
                    }
                    Err(_) => continue,
                }
            }

            if let Some(timeout) = timeout.filter(|limit| started.elapsed() >= *limit) {
                return Waited::TimedOut {
                    secs: timeout.as_secs(),
                };
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}
