//! Deterministic reasons for asking the decision model for another turn.
//!
//! Trigger selection is coordinator policy, not model output. Candidates are sorted
//! by urgency and deduplicated by their committed event and run revision, so a
//! scheduler poll cannot repeatedly spend requests on the same unchanged state.

use std::collections::BTreeSet;

/// Why the decision model may be consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TriggerKind {
    /// Cancellation wins over every provider request.
    Cancellation,
    /// A hard ceiling must be recorded before any more work is admitted.
    HardLimit,
    /// A failed attempt needs an explicit terminal/retry decision.
    FailureReview,
    /// A successful attempt is factual but not accepted yet.
    ResultReview,
    /// A worker's bounded question needs a decision.
    WorkerQuestion,
    /// A meaningful threshold was reached.
    BudgetThreshold,
    /// The approved plan has no more admissible work and synthesis is due.
    Synthesis,
}

impl TriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancellation => "cancel",
            Self::HardLimit => "hard_limit",
            Self::FailureReview => "failure_review",
            Self::ResultReview => "result_review",
            Self::WorkerQuestion => "worker_question",
            Self::BudgetThreshold => "budget_threshold",
            Self::Synthesis => "finish",
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Cancellation => 0,
            Self::HardLimit => 1,
            Self::FailureReview => 2,
            Self::ResultReview => 3,
            Self::WorkerQuestion => 4,
            Self::BudgetThreshold => 5,
            Self::Synthesis => 6,
        }
    }
}

/// A trigger candidate built from committed state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerCandidate {
    pub kind: TriggerKind,
    /// Stable event/attempt/question id. It is never model supplied.
    pub event_id: String,
    /// Run revision at which the candidate was observed.
    pub revision: i64,
    /// Task to focus on, when the trigger concerns one task.
    pub task_id: Option<String>,
}

/// The selected trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub kind: TriggerKind,
    pub event_id: String,
    pub revision: i64,
    pub task_id: Option<String>,
}

/// Select the most urgent unseen candidate.
///
/// Ties are deterministic: event id, then task id. `seen` is advanced only for
/// the candidate returned, so lower-priority work remains available if a caller
/// cannot apply the selected action.
pub fn select(
    candidates: impl IntoIterator<Item = TriggerCandidate>,
    seen: &mut BTreeSet<(String, i64)>,
) -> Option<Trigger> {
    let mut candidates: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| !candidate.event_id.is_empty())
        .filter(|candidate| !seen.contains(&(candidate.event_id.clone(), candidate.revision)))
        .collect();
    candidates.sort_by(|left, right| {
        left.kind
            .priority()
            .cmp(&right.kind.priority())
            .then_with(|| left.event_id.cmp(&right.event_id))
            .then_with(|| left.task_id.cmp(&right.task_id))
    });
    let candidate = candidates.into_iter().next()?;
    seen.insert((candidate.event_id.clone(), candidate.revision));
    Some(Trigger {
        kind: candidate.kind,
        event_id: candidate.event_id,
        revision: candidate.revision,
        task_id: candidate.task_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(kind: TriggerKind, id: &str) -> TriggerCandidate {
        TriggerCandidate {
            kind,
            event_id: id.to_string(),
            revision: 1,
            task_id: None,
        }
    }

    #[test]
    fn urgency_is_prioritized_and_repeated_events_are_suppressed() {
        let mut seen = BTreeSet::new();
        let first = select(
            [
                candidate(TriggerKind::ResultReview, "a2"),
                candidate(TriggerKind::FailureReview, "a1"),
                candidate(TriggerKind::BudgetThreshold, "budget"),
            ],
            &mut seen,
        )
        .unwrap();
        assert_eq!(first.kind, TriggerKind::FailureReview);
        assert_eq!(first.kind.as_str(), "failure_review");

        let second = select(
            [
                candidate(TriggerKind::FailureReview, "a1"),
                candidate(TriggerKind::ResultReview, "a2"),
            ],
            &mut seen,
        )
        .unwrap();
        assert_eq!(second.kind, TriggerKind::ResultReview);
        assert!(select([candidate(TriggerKind::FailureReview, "a1")], &mut seen).is_none());
    }

    #[test]
    fn a_new_revision_makes_the_same_event_eligible_again() {
        let mut seen = BTreeSet::new();
        assert!(select([candidate(TriggerKind::ResultReview, "a1")], &mut seen).is_some());
        let mut next = candidate(TriggerKind::ResultReview, "a1");
        next.revision = 2;
        assert!(select([next], &mut seen).is_some());
    }
}
