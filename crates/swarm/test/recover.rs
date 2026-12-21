//! Recovery across decision and reservation boundaries: uncertain work becomes
//! explicit failure/unknown, never a silent replay, and a second pass is a no-op.

use std::path::PathBuf;

use store::{AttemptStatus, NewSwarmTask, Store, SwarmStatus, TaskStatus};
use uuid::Uuid;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("swarm-recover-{tag}-{}", Uuid::now_v7()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("creating the scratch directory");
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("harness.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recovery_charges_uncertain_requests_and_reconciles_pending_decisions_once() {
    let scratch = Scratch::new("pending");
    let mut store = Store::open(scratch.db()).unwrap();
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
    store
        .create_task(NewSwarmTask {
            run_id: &run_id,
            id: "t1",
            plan_index: 0,
            title: "Inspect",
            brief: "read",
            acceptance: &["report".to_string()],
            role: "builder",
            agent: "",
            provider: "p",
            model: "m",
            capability: "repo_readonly",
            write_scopes: &[],
            depends_on: &[],
            exclusive: false,
        })
        .unwrap();
    store
        .set_task_status(&run_id, "t1", TaskStatus::Ready)
        .unwrap();
    store
        .set_task_status(&run_id, "t1", TaskStatus::Running)
        .unwrap();
    let worker = store
        .ensure_worker(&run_id, "builder", "", "p", "m")
        .unwrap();
    let attempt = store
        .start_attempt_reserved(&run_id, "t1", &worker.id, "", &[], 10, 1)
        .unwrap();
    store
        .begin_decision(&run_id, "result_review", "snap-pending", "p", "m", 10, 1)
        .unwrap();
    assert_eq!(store.reservation_totals(&run_id).unwrap().pending, 2);

    let first = crate::recover(&mut store, &run_id).unwrap();
    assert_eq!(first.interrupted, vec![attempt.id.clone()]);
    assert_eq!(first.failed_tasks, vec!["t1".to_string()]);
    assert_eq!(first.reconciled_decisions, 1);
    assert_eq!(first.reservation_rows, 2);
    assert_eq!(first.unknown_requests, 2);
    assert_eq!(
        store.get_attempt(&attempt.id).unwrap().unwrap().status,
        AttemptStatus::Failed
    );
    assert_eq!(
        store.get_task(&run_id, "t1").unwrap().unwrap().status,
        TaskStatus::Failed
    );
    let totals = store.reservation_totals(&run_id).unwrap();
    assert_eq!((totals.settled, totals.pending, totals.unknown), (0, 0, 2));
    assert_eq!(totals.charged(), 2);
    let decisions = store.list_decisions(&run_id).unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].status, "abandoned");

    let events = store.list_events(&run_id, 0, 100).unwrap();
    let recovered = events
        .iter()
        .filter(|event| event.event_type == "run_recovered")
        .count();
    assert_eq!(recovered, 1);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "decision_applied")
            .count(),
        0,
        "recovery never applies a decision"
    );

    // A second recovery changes nothing and appends no duplicate event.
    let second = crate::recover(&mut store, &run_id).unwrap();
    assert!(second.interrupted.is_empty());
    assert_eq!(second.reconciled_decisions, 0);
    assert_eq!(second.reservation_rows, 0);
    assert_eq!(second.unknown_requests, 0);
    assert_eq!(
        store
            .list_events(&run_id, 0, 100)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "run_recovered")
            .count(),
        1
    );
    assert_eq!(store.reservation_totals(&run_id).unwrap().unknown, 2);
    assert_eq!(
        store.list_decisions(&run_id).unwrap()[0].status,
        "abandoned"
    );
    assert_eq!(
        store.get_attempt(&attempt.id).unwrap().unwrap().status,
        AttemptStatus::Failed
    );
}
