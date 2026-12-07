//! In-memory `DecisionStore` implementation.

use std::collections::BTreeMap;
use std::sync::RwLock;

use anyhow::{bail, Result};

use super::decisions::{
	Decision, DecisionId, DecisionStats, DecisionStore, MAX_OPTIONS, MAX_OPTION_CHARS,
	MAX_QUESTION_CHARS, MIN_OPTIONS, NewDecision,
};

/// A `DecisionStore` backed by an in-memory `BTreeMap`, ordered newest-first.
///
/// Good enough for testing and single-session use. Persistence across restarts
/// is intentionally out of scope for this crate; a SQLite-backed store can be
/// added later by implementing `DecisionStore` against `crates/store`.
pub struct MemoryDecisionStore {
	inner: RwLock<BTreeMap<DecisionId, Decision>>,
}

impl Default for MemoryDecisionStore {
	fn default() -> Self {
		Self::new()
	}
}

impl MemoryDecisionStore {
	pub fn new() -> Self {
		Self {
			inner: RwLock::new(BTreeMap::new()),
		}
	}
}

impl DecisionStore for MemoryDecisionStore {
	fn ask(&self, new: NewDecision) -> Result<Decision> {
		if new.question.trim().is_empty() {
			bail!("decision question is empty; name what to choose between");
		}
		if new.question.chars().count() > MAX_QUESTION_CHARS {
			bail!(
				"decision question is {} characters (limit {MAX_QUESTION_CHARS}); shorten it",
				new.question.chars().count()
			);
		}
		let option_count = new.options.len();
		if option_count < MIN_OPTIONS || option_count > MAX_OPTIONS {
			bail!(
				"decision needs between {MIN_OPTIONS} and {MAX_OPTIONS} options, got {option_count}"
			);
		}
		for (index, option) in new.options.iter().enumerate() {
			if option.trim().is_empty() {
				bail!(
					"option {index} is empty; every option must name something to choose"
				);
			}
			if option.chars().count() > MAX_OPTION_CHARS {
				bail!(
					"option {index} is {} characters (limit {MAX_OPTION_CHARS}); shorten it",
					option.chars().count()
				);
			}
		}
		let decision = Decision::owned(
			new.question,
			new.options,
			new.context,
			new.owner,
			new.owner_label,
		);
		let id = decision.id;
		self.inner.write().unwrap().insert(id, decision.clone());
		Ok(decision)
	}

	fn answer(&self, id: DecisionId, index: usize) -> Result<Decision> {
		let mut map = self.inner.write().unwrap();
		let decision = map.get_mut(&id).ok_or_else(|| {
			anyhow::anyhow!("decision {} not found", id.short())
		})?;
		if decision.answer.is_some() || decision.answer_text.is_some() {
			bail!("decision {} already answered", id.short());
		}
		if index >= decision.options.len() {
			bail!(
				"option {} is out of range (decision {} has {} options)",
				index,
				id.short(),
				decision.options.len()
			);
		}
		decision.answer = Some(index);
		Ok(decision.clone())
	}

	fn answer_text(&self, id: DecisionId, text: String) -> Result<Decision> {
		let trimmed = text.trim();
		if trimmed.is_empty() {
			bail!("decision {} free-text answer is empty; type something or pick a numbered option", id.short());
		}
		if trimmed.chars().count() > MAX_OPTION_CHARS {
			bail!(
				"decision {} free-text answer is {} characters (limit {MAX_OPTION_CHARS}); shorten it",
				id.short(),
				trimmed.chars().count()
			);
		}
		let mut map = self.inner.write().unwrap();
		let decision = map.get_mut(&id).ok_or_else(|| {
			anyhow::anyhow!("decision {} not found", id.short())
		})?;
		if decision.answer.is_some() || decision.answer_text.is_some() {
			bail!("decision {} already answered", id.short());
		}
		decision.answer_text = Some(text.trim().to_string());
		Ok(decision.clone())
	}

	fn get(&self, id: DecisionId) -> Result<Decision> {
		let map = self.inner.read().unwrap();
		map.get(&id)
			.cloned()
			.ok_or_else(|| anyhow::anyhow!("decision {} not found", id.short()))
	}

	fn list(&self) -> Vec<Decision> {
		let map = self.inner.read().unwrap();
		let mut decisions: Vec<_> = map.values().cloned().collect();
		decisions.reverse();
		decisions
	}

	fn pending(&self) -> Vec<Decision> {
		let map = self.inner.read().unwrap();
		let mut decisions: Vec<_> = map
			.values()
			.filter(|decision| decision.answer.is_none() && decision.answer_text.is_none())
			.cloned()
			.collect();
		decisions.reverse();
		decisions
	}

	fn stats(&self) -> DecisionStats {
		let map = self.inner.read().unwrap();
		let mut stats = DecisionStats::default();
		for decision in map.values() {
			stats.total += 1;
			if decision.answer.is_some() || decision.answer_text.is_some() {
				stats.answered += 1;
			} else {
				stats.pending += 1;
			}
		}
		stats
	}

	fn clear(&self) {
		self.inner.write().unwrap().clear();
	}

	fn remove(&self, id: DecisionId) -> Result<()> {
		let mut map = self.inner.write().unwrap();
		if map.remove(&id).is_none() {
			bail!("decision {} not found", id.short());
		}
		Ok(())
	}
}
