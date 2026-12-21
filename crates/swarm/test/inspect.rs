//! Read-only run inspection: bounded DTOs, deterministic rendering and no side
//! effects on decisions, reservations, events or cursors.

use crate::inspect::{MAX_INSPECTION_TEXT, clip_text, inspect, render};
use serde_json::json;
use std::path::PathBuf;
use store::{NewSwarmTask, Store, SwarmStatus, TaskStatus};
use uuid::Uuid;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("swarm-inspect-{tag}-{}", Uuid::now_v7()));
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

fn open_store(scratch: &Scratch) -> Store {
    Store::open(scratch.db()).expect("opening the harness database")
}

fn seed_run(store: &mut Store) -> String {
    let run_id = Uuid::now_v7().to_string();
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "p",
            base_url: "http://127.0.0.1:1",
            model: "m",
            dialect: "openai",
            cwd: "/tmp/project",
            system_prompt: "",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            parent_id: "",
            agent: "",
        })
        .unwrap();
    store
        .create_run(
            &run_id,
            "owner",
            &orchestrator.id,
            "/tmp/project",
            SwarmStatus::Active,
            1,
        )
        .unwrap();
    let long_goal = "g".repeat(MAX_INSPECTION_TEXT + 100);
    store
        .append_event(
            &run_id,
            "",
            "",
            "",
            "orchestrator",
            "orch",
            "run_created",
            &json!({"goal": long_goal, "limits": {"max_requests_total": 9}}),
        )
        .unwrap();
    store
        .create_task(NewSwarmTask {
            run_id: &run_id,
            id: "t1",
            plan_index: 0,
            title: "Build",
            brief: "build it",
            acceptance: &["works".to_string()],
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
        .start_attempt(&run_id, "t1", &worker.id, "", &[])
        .unwrap();
    store
        .record_evidence(
            &run_id,
            "e1",
            "t1",
            &attempt.id,
            "completed",
            &"x".repeat(MAX_INSPECTION_TEXT + 50),
            MAX_INSPECTION_TEXT as i64,
            false,
        )
        .unwrap();
    store
        .begin_decision(&run_id, "result_review", "snap-1", "p", "m", 9, 1)
        .unwrap();
    store
        .record_decision_response(
            &run_id,
            1,
            &json!({"action": "accept_result", "task_id": "t1"}).to_string(),
            "",
            10,
            5,
        )
        .unwrap();
    store
        .record_usage(&orchestrator.id, store::RequestKind::Swarm, "m", 10, 5)
        .unwrap();
    run_id
}

#[test]
fn inspection_reads_the_ledger_without_moving_anything() {
    let scratch = Scratch::new("read-only");
    let mut store = open_store(&scratch);
    let run_id = seed_run(&mut store);

    let before_events = store.list_events(&run_id, 0, 1000).unwrap().len();
    let before_decisions = store.list_decisions(&run_id).unwrap();
    let before_tasks = store.list_tasks(&run_id).unwrap();
    let before_attempts = store.list_attempts(&run_id).unwrap();
    let before_evidence = store.list_evidence(&run_id).unwrap();
    let before_reservations = store.list_reservations(&run_id, 1000).unwrap();

    let first = inspect(&store, &run_id).unwrap();
    assert_eq!(first.status, SwarmStatus::Active);
    assert_eq!(first.revision, 0);
    assert!(first.goal.ends_with("[truncated]"));
    assert!(first.goal.chars().count() <= MAX_INSPECTION_TEXT + 12);
    assert_eq!(
        first.limits.as_ref().unwrap(),
        &json!({"max_requests_total": 9})
    );
    assert_eq!(first.tasks.len(), 1);
    assert_eq!(first.tasks[0].status, "running");
    assert_eq!(first.attempts.len(), 1);
    assert_eq!(first.attempts[0].status, "running");
    assert_eq!(first.evidence.len(), 1);
    assert!(first.evidence[0].excerpt.ends_with("[truncated]"));
    assert_eq!(first.decisions.len(), 1);
    assert_eq!(first.decisions[0].status, "decoded");
    assert_eq!(first.decisions[0].usage_input, 10);
    assert_eq!(first.decisions[0].usage_output, 5);
    assert_eq!(first.reservations.len(), 1);
    assert_eq!(first.reservations[0].kind, "decision");
    assert_eq!(first.charged_requests, 1);
    assert_eq!(first.pending_requests, 1);
    assert_eq!(first.remaining_requests, Some(8));
    assert_eq!(first.usage.len(), 1);
    assert_eq!(first.usage[0].kind, "swarm");
    assert_eq!(first.usage[0].input, 10);
    assert_eq!(first.usage[0].output, 5);
    assert!(first.events[0].payload_excerpt.ends_with("[truncated]"));
    assert_eq!(render(&first), render(&inspect(&store, &run_id).unwrap()));

    // Nothing was appended, settled, applied or moved.
    assert_eq!(
        store.list_events(&run_id, 0, 1000).unwrap().len(),
        before_events
    );
    assert_eq!(
        format!("{:?}", store.list_decisions(&run_id).unwrap()),
        format!("{:?}", before_decisions)
    );
    assert_eq!(
        format!("{:?}", store.list_tasks(&run_id).unwrap()),
        format!("{:?}", before_tasks)
    );
    assert_eq!(
        format!("{:?}", store.list_attempts(&run_id).unwrap()),
        format!("{:?}", before_attempts)
    );
    assert_eq!(
        format!("{:?}", store.list_evidence(&run_id).unwrap()),
        format!("{:?}", before_evidence)
    );
    assert_eq!(
        format!("{:?}", store.list_reservations(&run_id, 1000).unwrap()),
        format!("{:?}", before_reservations)
    );
    assert_eq!(store.run_revision(&run_id).unwrap(), 0);

    let text = render(&first);
    assert!(text.contains("swarm run "));
    assert!(text.contains("## Tasks"));
    assert!(text.contains("## Decisions"));
    assert!(text.contains("## Reservations"));
    assert!(text.contains("requests remaining: 8"));
    assert!(text.contains("## Usage"));
}

#[test]
fn final_answer_comes_from_the_finish_event() {
    let scratch = Scratch::new("finish");
    let mut store = open_store(&scratch);
    let run_id = seed_run(&mut store);
    store
        .append_event(
            &run_id,
            "",
            "",
            "",
            "coordinator",
            "decision",
            "run_finished",
            &json!({"outcome": "completed", "answer": "the answer"}),
        )
        .unwrap();
    let inspection = inspect(&store, &run_id).unwrap();
    assert_eq!(inspection.final_answer, "the answer");
    assert_eq!(inspection.outcome, "completed");
    let text = render(&inspection);
    assert!(text.contains("## Final answer"));
    assert!(text.contains("the answer"));
}

#[test]
fn inspection_refuses_an_unknown_run_and_clips_text() {
    let scratch = Scratch::new("unknown");
    let store = open_store(&scratch);
    assert!(inspect(&store, "missing").is_err());
    assert_eq!(clip_text("short", 10), "short");
    let clipped = clip_text("0123456789abcdef", 10);
    assert_eq!(clipped, "0123456789 [truncated]");
}
