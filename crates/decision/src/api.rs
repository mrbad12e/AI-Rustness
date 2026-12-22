//! Handle to the process-wide decision list.
//!
//! The model's `decision_ask`/`decision_list` tools (`crates/tools`) and the
//! TUI panel both go through this type. It wraps a `MemoryDecisionStore` and
//! records every mutation's resulting list as a JSON snapshot, so a front end
//! can render exactly what the tools produced without polling.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::decisions::{Decision, DecisionId, DecisionStats, DecisionStore, NewDecision};
use crate::memory::MemoryDecisionStore;
use crate::{
    DecisionItem, DecisionReply, DecisionRequest, DecisionResponder, DecisionSnapshot, Waited,
};
use anyhow::Result;

/// Shared handle over an in-memory decision store.
///
/// Cloneable so a caller can keep one for the duration of a turn without
/// borrowing the process-wide `OnceLock`. The `Arc` keeps every clone pointing
/// at the same list.
#[derive(Clone, Default)]
pub struct DecisionApi {
    store: Arc<MemoryDecisionStore>,
    /// Invoked with a fresh snapshot after every successful mutation, so a
    /// front end can show the list without polling or guessing what changed.
    listener: Arc<Mutex<Option<Arc<dyn Fn(DecisionSnapshot) + Send + Sync>>>>,
    /// The session the UI is showing, so a snapshot can mark which group is the
    /// main list. Set by the front end; tools never read it.
    ui_owner: Arc<Mutex<Option<String>>>,
    /// An installed responder answers a decision on the calling thread when
    /// `ask_and_wait` is used (the REPL's stdin loop, for example).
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

    /// Tell the UI which owner is the session it is presenting. The snapshot
    /// carries this id so the pane can place that group first and the status
    /// line can report its progress.
    pub fn set_ui_owner(&self, owner: Option<String>) {
        *self.ui_owner.lock().unwrap_or_else(|e| e.into_inner()) = owner;
    }

    /// Register a callback that runs after each successful mutation.
    ///
    /// The callback receives the complete new list rather than a delta: a
    /// panel that repaints from a full snapshot cannot drift out of sync, and a
    /// dropped or coalesced notification is harmless on the next repaint.
    pub fn set_listener(&self, listener: Option<Arc<dyn Fn(DecisionSnapshot) + Send + Sync>>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = listener;
    }

    /// Install a responder that answers decisions on the calling thread.
    ///
    /// `None` removes it. When no responder and no listener are installed,
    /// `ask_and_wait` returns `Waited::Unavailable` immediately instead of
    /// blocking, so non-interactive runs (`--prompt`, schedules, sub-agents)
    /// never hang.
    pub fn set_responder(&self, responder: Option<Arc<dyn DecisionResponder + Send + Sync>>) {
        *self.responder.lock().unwrap_or_else(|e| e.into_inner()) = responder;
    }

    /// True when a human or front end can answer a decision right now: a
    /// responder is installed or a listener is watching the snapshot.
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
        // Clone the callback out before calling it so a listener that reads the
        // list back cannot deadlock on this lock.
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

    /// Like [`DecisionApi::ask_owned`], but `multiple` allows a set answer so a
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
    ///
    /// Errors if the decision is single-select, the list is empty or has a
    /// duplicate, or an index is out of range.
    pub fn answer_many(&self, id: DecisionId, indices: Vec<usize>) -> Result<Decision> {
        let decision = self.store.answer_many(id, indices)?;
        self.emit();
        Ok(decision)
    }

    /// Record a free-text answer for `id` (answering in your own words instead
    /// of picking one of the numbered options). Errors if the id does not
    /// exist or is already answered; `answer` (the option index) stays `None`.
    pub fn answer_with_text(&self, id: DecisionId, text: String) -> Result<Decision> {
        let decision = self.store.answer_text(id, text)?;
        self.emit();
        Ok(decision)
    }

    /// Answer the newest pending decision of `ui_owner` with its n-th (1-based)
    /// **option**.
    ///
    /// This is what `/decide <n>` means: the pending question is already on
    /// screen with its options numbered, so the number the user types is the
    /// option, not a second list of questions. (An earlier version indexed the
    /// list of pending decisions here, which made `/decide 2` answer the newest
    /// question with option 1 — a plausible-looking wrong answer.)
    ///
    /// Errors name what is actually wrong: nothing pending, or a number past the
    /// end of the option list.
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

    /// The 1-based number `decision_ask` should print next to each of a
    /// decision's options, and that `/decide <n>` accepts.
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

    /// List every owner's decisions (the historical behaviour).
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

    /// Resolve a full UUID or a prefix of it, or of the short handle, to a
    /// single id. Errors explain what to try next.
    pub fn resolve(&self, raw: &str) -> Result<DecisionId> {
        self.resolve_for(None, raw)
    }

    /// Like [`DecisionApi::resolve`], but only considers decisions owned by
    /// `owner`. A sub-agent must not be able to answer the leader's decision
    /// just because it guessed a handle.
    pub fn resolve_for(&self, owner: Option<&str>, raw: &str) -> Result<DecisionId> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(anyhow::anyhow!(
                "empty decision id; run decision_list to see the current ids"
            ));
        }
        if let Ok(id) = DecisionId::parse(raw) {
            // A full id is still checked against the owner when one is given:
            // scoping only the prefix search would leave the escalation path
            // (paste a sibling's full id) wide open.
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

    /// Remove every decision. Used when the UI starts or switches sessions so a
    /// previous session's decisions cannot linger in the pane.
    pub fn clear(&self) {
        self.store.clear();
        self.emit();
    }

    /// Remove one decision. Used by `/new` cleanup. Errors if it does not exist.
    pub fn remove(&self, id: DecisionId) -> Result<()> {
        self.store.remove(id)?;
        self.emit();
        Ok(())
    }

    /// The whole tool-side flow: store the decision, emit it to any listener,
    /// then wait for an answer.
    ///
    /// - No responder and no listener ⇒ `Waited::Unavailable` immediately (no
    ///   sleep), so `--prompt`/schedules/sub-agents never hang.
    /// - Otherwise the loop asks the installed responder **on every pass**, and
    ///   re-reads the stored decision, every 25 ms until answered or until
    ///   `timeout` elapses (`Waited::TimedOut`).
    ///
    /// Asking every pass is what makes the TUI work: its responder answers
    /// *asynchronously* — the keystroke arrives on the UI event loop, not on the
    /// thread blocked in `spawn_blocking` — so it returns `None` until the answer
    /// is in its channel. Calling it once and then only re-reading the store left
    /// the panel's answer to be applied when nothing was left to apply it (the
    /// turn sat "working…" with the decision still pending). A responder that
    /// shows a prompt owns its own "already asked" guard for the same reason;
    /// `TuiDecisionResponder` remembers the decision id it put on screen.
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
    /// checkboxes (a set) instead of one option. Free text still works and, per
    /// the chosen rule, either the ticks or the text is submitted — never both.
    /// Pass `None` for `timeout` to wait without a deadline.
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
        // 1. Store the decision so a panel can render it. `ask_owned` already
        //    emitted the snapshot to any listener, so this must not emit again:
        //    a panel would repaint twice and a test counting notifications would
        //    see two events for one ask.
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

        // 2. No responder and no listener ⇒ fail open immediately.
        // Keep this turn's responder: a cancelled wait must not prompt the next turn.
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
            // 3. An answer already recorded — by `/decide`, by the TUI's
            //    responder calling `answer_with_text`, or by anything else that
            //    holds the API — wins over asking again. `is_answered` covers
            //    every form (option, set, free text); a text-only answer on a
            //    multiple decision is a legitimate outcome, not a missing one.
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
                // A responder that answers out of range is a bug, not a choice:
                // say so rather than recording an option that does not exist.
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
                    // Lost a race with another answer: report what was recorded.
                    Err(_) => continue,
                }
            }

            if let Some(timeout) = timeout.filter(|limit| started.elapsed() >= *limit) {
                return Waited::TimedOut {
                    secs: timeout.as_secs(),
                };
            }
            // Sleep outside any lock so a concurrent `answer_by_number` can run.
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}
