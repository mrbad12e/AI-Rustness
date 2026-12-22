//! Budget reservations and atomic decision commits: boundary checks, settlement
//! exactly once, stale/duplicate suppression and crash reconciliation.

use std::fs;
use std::path::PathBuf;

use crate::Store;
use crate::swarm::SwarmStatus;
use crate::swarm_decision::{DecisionCommit, DecisionEffect};
use crate::swarm_work::{NewSwarmTask, TaskStatus};
use serde_json::json;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("my-rust-harness-store-{}-{}", tag, Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("harness.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn new_run(store: &mut Store) -> String {
    let run_id = Uuid::now_v7().to_string();
    store
        .create_run(
            &run_id,
            "owner",
            "orch",
            "/tmp/project",
            SwarmStatus::Active,
            1,
        )
        .unwrap();
    run_id
}

fn add_task(store: &mut Store, run_id: &str, id: &str, index: usize) {
    store
        .create_task(NewSwarmTask {
            run_id,
            id,
            plan_index: index,
            title: id,
            brief: "do it",
            acceptance: &[],
            role: "builder",
            agent: "",
            provider: "",
            model: "",
            capability: "repo_readonly",
            write_scopes: &[],
            depends_on: &[],
            exclusive: false,
        })
        .unwrap();
}

fn awaiting_review(store: &mut Store, run_id: &str, task_id: &str) {
    store
        .set_task_status(run_id, task_id, TaskStatus::Ready)
        .unwrap();
    store
        .set_task_status(run_id, task_id, TaskStatus::Running)
        .unwrap();
    store
        .set_task_status(run_id, task_id, TaskStatus::AwaitingReview)
        .unwrap();
}

#[test]
fn reservation_boundaries_and_settlement_are_exact_once() {
    let mut store = Store::open_in_memory().unwrap();
    let run_id = new_run(&mut store);

    let first = store
        .reserve_request(&run_id, "plan", "1", 2, 3, 1)
        .unwrap();
    assert_eq!(first.requests, 2);
    // limit-1 boundary: 2 charged + 1 reserved = 3 fits.
    let error = store
        .reserve_request(&run_id, "plan", "2", 1, 3, 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("budget exhausted"), "{error}");
    // Exactly at limit (reserve 0) fits.
    assert!(store.reserve_request(&run_id, "plan", "2", 1, 3, 0).is_ok());
    // One over limit is refused.
    assert!(
        store
            .reserve_request(&run_id, "plan", "3", 1, 3, 0)
            .is_err()
    );

    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!((totals.settled, totals.pending, totals.unknown), (0, 3, 0));

    assert!(
        store
            .settle_reservation(&run_id, &first.reservation_id, "settled")
            .unwrap()
    );
    // Duplicate settlement changes nothing.
    assert!(
        !store
            .settle_reservation(&run_id, &first.reservation_id, "settled")
            .unwrap()
    );
    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!((totals.settled, totals.pending, totals.unknown), (2, 1, 0));
    assert_eq!(totals.charged(), 3);

    assert_eq!(
        store
            .settle_reservations(&run_id, "plan", "2", "unknown")
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .settle_reservations(&run_id, "plan", "2", "settled")
            .unwrap(),
        0,
        "a settled/unknown reservation cannot be charged twice"
    );
    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!((totals.settled, totals.pending, totals.unknown), (2, 0, 1));
}

#[test]
fn pending_reservations_survive_reopen_and_are_charged_as_unknown() {
    let dir = TempDir::new("reservation-reopen");
    let run_id = {
        let mut store = Store::open(dir.db()).unwrap();
        let run_id = new_run(&mut store);
        store
            .reserve_request(&run_id, "attempt", "attempt-1", 1, 5, 1)
            .unwrap();
        run_id
    };

    let mut store = Store::open(dir.db()).unwrap();
    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!((totals.settled, totals.pending, totals.unknown), (0, 1, 0));
    assert_eq!(
        store
            .settle_pending_reservations(&run_id, "unknown")
            .unwrap(),
        1
    );
    // Recovery is idempotent: a second pass finds nothing pending.
    assert_eq!(
        store
            .settle_pending_reservations(&run_id, "unknown")
            .unwrap(),
        0
    );
    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!((totals.settled, totals.pending, totals.unknown), (0, 0, 1));
}

#[test]
fn begin_decision_reserves_budget_and_keeps_synthesis_headroom() {
    let mut store = Store::open_in_memory().unwrap();
    let run_id = new_run(&mut store);

    // limit 3: two non-finish decisions each keep one request for synthesis.
    let first = store
        .begin_decision(&run_id, "result_review", "s1", "p", "m", 3, 1)
        .unwrap();
    let second = store
        .begin_decision(&run_id, "result_review", "s2", "p", "m", 3, 1)
        .unwrap();
    assert_eq!((first, second), (1, 2));
    assert!(
        store
            .begin_decision(&run_id, "result_review", "s3", "p", "m", 3, 1)
            .is_err(),
        "optional review cannot spend the reserved synthesis request"
    );
    let decisions = store.list_decisions(&run_id).unwrap();
    assert_eq!(decisions.len(), 2);
    assert!(decisions.iter().all(|row| row.status == "pending"));
    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!(totals.pending, 2);

    // The finish turn itself may use the remaining request.
    let finish = store
        .begin_decision(&run_id, "finish", "s3", "p", "m", 3, 0)
        .unwrap();
    assert_eq!(finish, 3);
}

#[test]
fn commit_decision_applies_once_and_stale_or_cancelled_replies_have_no_effect() {
    let mut store = Store::open_in_memory().unwrap();
    let run_id = new_run(&mut store);
    add_task(&mut store, &run_id, "t1", 0);
    awaiting_review(&mut store, &run_id, "t1");
    store
        .record_evidence(
            &run_id,
            "e-t1-a1",
            "t1",
            "a1",
            "completed",
            "report",
            6,
            false,
        )
        .unwrap();

    let round = store
        .begin_decision(&run_id, "result_review", "r0-d1", "p", "m", 10, 1)
        .unwrap();
    store
        .record_decision_response(&run_id, round, "{}", "", 10, 5)
        .unwrap();
    let evidence = vec!["e-t1-a1".to_string()];
    let effect = DecisionEffect::AcceptResult {
        task_id: "t1".to_string(),
        evidence_ids: evidence.clone(),
    };
    let payload = json!({"round": round, "action": "accept_result"});
    assert_eq!(
        store
            .commit_decision(
                &run_id,
                round,
                0,
                "r0-d1",
                "ok",
                "accept_result",
                "t1",
                &payload,
                &effect,
            )
            .unwrap(),
        DecisionCommit::Applied
    );
    assert_eq!(store.run_revision(&run_id).unwrap(), 1);
    assert_eq!(
        store.get_task(&run_id, "t1").unwrap().unwrap().status,
        TaskStatus::Completed
    );
    assert!(
        store
            .get_evidence(&run_id, "e-t1-a1")
            .unwrap()
            .unwrap()
            .accepted
    );
    let events_after_apply = store.list_events(&run_id, 0, 100).unwrap().len();
    assert_eq!(
        store
            .list_events(&run_id, 0, 100)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "decision_applied")
            .count(),
        1
    );

    // Duplicate delivery applies nothing and appends no second event.
    assert_eq!(
        store
            .commit_decision(
                &run_id,
                round,
                1,
                "r0-d1",
                "again",
                "accept_result",
                "t1",
                &payload,
                &effect,
            )
            .unwrap(),
        DecisionCommit::Duplicate
    );
    assert_eq!(store.run_revision(&run_id).unwrap(), 1);
    assert_eq!(
        store.list_events(&run_id, 0, 100).unwrap().len(),
        events_after_apply
    );

    // A fresh decision built on revision 1 but committed against a stale
    // expected revision is rejected with no effect.
    add_task(&mut store, &run_id, "t2", 1);
    awaiting_review(&mut store, &run_id, "t2");
    store
        .record_evidence(
            &run_id,
            "e-t2-a2",
            "t2",
            "a2",
            "completed",
            "report",
            6,
            false,
        )
        .unwrap();
    let stale_round = store
        .begin_decision(&run_id, "result_review", "r1-d2", "p", "m", 10, 1)
        .unwrap();
    store
        .record_decision_response(&run_id, stale_round, "{}", "", 1, 1)
        .unwrap();
    let stale_effect = DecisionEffect::AcceptResult {
        task_id: "t2".to_string(),
        evidence_ids: vec!["e-t2-a2".to_string()],
    };
    assert_eq!(
        store
            .commit_decision(
                &run_id,
                stale_round,
                0,
                "r1-d2",
                "stale",
                "accept_result",
                "t2",
                &payload,
                &stale_effect,
            )
            .unwrap(),
        DecisionCommit::Stale
    );
    assert_eq!(store.run_revision(&run_id).unwrap(), 1);
    assert_eq!(
        store.get_task(&run_id, "t2").unwrap().unwrap().status,
        TaskStatus::AwaitingReview
    );

    // Cancellation racing an action wins: no task or revision changes.
    let cancel_round = store
        .begin_decision(&run_id, "result_review", "r1-d3", "p", "m", 10, 1)
        .unwrap();
    store
        .record_decision_response(&run_id, cancel_round, "{}", "", 1, 1)
        .unwrap();
    store
        .set_run_status(&run_id, SwarmStatus::Cancelling)
        .unwrap();
    assert_eq!(
        store
            .commit_decision(
                &run_id,
                cancel_round,
                1,
                "r1-d3",
                "cancel race",
                "accept_result",
                "t2",
                &payload,
                &stale_effect,
            )
            .unwrap(),
        DecisionCommit::Cancelled
    );
    assert_eq!(store.run_revision(&run_id).unwrap(), 1);
    assert_eq!(
        store.get_task(&run_id, "t2").unwrap().unwrap().status,
        TaskStatus::AwaitingReview
    );
}

#[test]
fn reconcile_interrupted_decisions_is_idempotent() {
    let mut store = Store::open_in_memory().unwrap();
    let run_id = new_run(&mut store);
    store
        .begin_decision(&run_id, "result_review", "s1", "p", "m", 10, 1)
        .unwrap();
    let decoded = store
        .begin_decision(&run_id, "result_review", "s2", "p", "m", 10, 1)
        .unwrap();
    store
        .record_decision_response(&run_id, decoded, "{}", "", 1, 1)
        .unwrap();

    assert_eq!(store.reconcile_interrupted_decisions(&run_id).unwrap(), 2);
    let decisions = store.list_decisions(&run_id).unwrap();
    assert_eq!(decisions[0].status, "abandoned");
    assert_eq!(decisions[1].status, "stale");
    assert_eq!(
        store.reconcile_interrupted_decisions(&run_id).unwrap(),
        0,
        "reconciliation is idempotent"
    );
}
