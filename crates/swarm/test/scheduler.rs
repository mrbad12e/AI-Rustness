//! The scheduler's offline half: ordering, the exclusive marker, the provider queue,
//! sleep/wake and the finished run — all decided from the ledger, with no provider.
//!
//! `Store::open_in_memory` is `#[cfg(test)]` inside `store`, so it is not visible from
//! this crate's tests; a file database in a scratch directory is the equivalent, and
//! the guard must be bound to a named local or its `Drop` deletes the directory before
//! the test writes into it.

use std::path::PathBuf;

use crate::{Limits, RunOutcome, decide};
use store::{AttemptStatus, NewSwarmTask, Store, SwarmStatus, TaskStatus, WorkerStatus};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("swarm-sched-{tag}-{}", uuid::Uuid::now_v7()));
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

/// A run with an orchestrator session, so `decide` can resolve a default provider.
fn setup(scratch: &Scratch) -> (Store, String) {
    let mut store = Store::open(scratch.db()).expect("opening the database");
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "nvidia",
            base_url: "http://127.0.0.1:1",
            model: "worker-model",
            dialect: "openai",
            cwd: "/tmp/project",
            system_prompt: "orchestrator",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[],
            parent_id: "",
            agent: "swarm-god",
        })
        .expect("creating the orchestrator session");
    let run_id = uuid::Uuid::now_v7().to_string();
    store
        .create_run(
            &run_id,
            "owner",
            &orchestrator.id,
            "/tmp/project",
            SwarmStatus::Active,
            1,
        )
        .expect("creating the run");
    (store, run_id)
}

fn add_task(
    store: &mut Store,
    run_id: &str,
    id: &str,
    index: usize,
    role: &str,
    depends_on: &[&str],
    exclusive: bool,
) {
    let depends: Vec<String> = depends_on.iter().map(|dep| dep.to_string()).collect();
    store
        .create_task(NewSwarmTask {
            run_id,
            id,
            plan_index: index,
            title: id,
            brief: "do it",
            acceptance: &[],
            role,
            agent: "",
            provider: "",
            model: "",
            capability: "repo_readonly",
            write_scopes: &[],
            depends_on: &depends,
            exclusive,
        })
        .expect("creating a task");
}

/// Binds a session for a role's worker, as the host does.
fn bind_worker(store: &mut Store, run_id: &str, role: &str) -> String {
    let worker = store
        .ensure_worker(run_id, role, "", "nvidia", "worker-model")
        .expect("ensuring a worker");
    store
        .set_worker_session(&worker.id, &format!("session-{}-{role}", run_id))
        .expect("binding a session");
    worker.id
}

fn event_types(store: &Store, run_id: &str) -> Vec<String> {
    store
        .list_events(run_id, 0, 1000)
        .expect("listing events")
        .into_iter()
        .map(|event| event.event_type)
        .collect()
}

#[test]
fn a_task_starts_only_after_its_dependency_completes() {
    let scratch = Scratch::new("order");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "docs", &["t1"], false);
    bind_worker(&mut store, &run_id, "builder");
    bind_worker(&mut store, &run_id, "docs");

    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let started: Vec<&str> = first.starts.iter().map(|s| s.task.id.as_str()).collect();
    assert_eq!(started, vec!["t1"], "t2 waits for t1");

    // Completing t1 is what makes t2 ready; nothing else does.
    store
        .set_task_status(&run_id, "t1", TaskStatus::Completed)
        .expect("completing t1");
    let attempt = &first.starts[0].attempt;
    store
        .finish_attempt(&attempt.id, AttemptStatus::Completed, "", 10, &[])
        .expect("finishing the attempt");
    store
        .set_worker_status(&first.starts[0].worker.id, WorkerStatus::Idle, "")
        .expect("the worker is idle again");

    let second = decide(&mut store, &run_id, &Limits::default()).expect("a second pass");
    let started: Vec<&str> = second.starts.iter().map(|s| s.task.id.as_str()).collect();
    assert_eq!(started, vec!["t2"]);
    assert!(
        event_types(&store, &run_id)
            .iter()
            .any(|kind| kind == "task_ready"),
        "readiness is a recorded fact, not an inference"
    );
}

#[test]
fn the_exclusive_marker_blocks_in_both_directions() {
    let scratch = Scratch::new("exclusive");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "verify", &[], true);
    bind_worker(&mut store, &run_id, "builder");
    bind_worker(&mut store, &run_id, "verify");

    // A non-exclusive task is running, so the exclusive one must wait.
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert_eq!(first.starts.len(), 1, "{:?}", first.starts);
    let second = decide(&mut store, &run_id, &Limits::default()).expect("a second pass");
    assert!(second.starts.is_empty(), "the exclusive task must wait");
    assert!(
        second
            .blocked
            .iter()
            .any(|(task, holder)| task == "t2" && holder == "t1"),
        "the block must name its holder: {:?}",
        second.blocked
    );
    // The block names the holder, so "nothing is moving" has one answer.
    let blocked = store
        .list_events(&run_id, 0, 1000)
        .expect("listing events")
        .into_iter()
        .find(|event| event.event_type == "task_blocked")
        .expect("a block was recorded");
    assert_eq!(blocked.task_id, "t2");
    assert_eq!(blocked.payload_json["holder"], "t1");
}

#[test]
fn a_queue_names_the_provider_and_does_not_start_the_second_task() {
    let scratch = Scratch::new("cap");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder-2", &[], false);
    bind_worker(&mut store, &run_id, "builder");
    bind_worker(&mut store, &run_id, "builder-2");

    // The default cap is one attempt per provider: two roles, one account.
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert_eq!(first.starts.len(), 1, "one slot, one start");
    let queued = store
        .list_workers(&run_id)
        .expect("workers")
        .into_iter()
        .find(|worker| worker.role == "builder-2")
        .expect("the second worker exists");
    assert_eq!(queued.status, WorkerStatus::Queued);
    assert_eq!(queued.queued_for, "nvidia");
    assert!(
        event_types(&store, &run_id)
            .iter()
            .any(|kind| kind == "worker_queued"),
        "a queue is recorded once, naming the provider"
    );
}

#[test]
fn a_sleeping_worker_wakes_on_a_completed_dependency() {
    let scratch = Scratch::new("wake");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    let worker = bind_worker(&mut store, &run_id, "builder");
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let attempt = first.starts[0].attempt.clone();

    // The worker finished its part and waits for t1 (which it is itself… it waits on
    // a *dependency* task in the real design; here t1 is the only task, so the wake
    // condition names it and its completion is what resumes the turn).
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Sleeping,
            "",
            5,
            &["t1".to_string()],
        )
        .expect("sleeping");
    store
        .set_worker_status(&worker, WorkerStatus::Sleeping, "")
        .expect("the worker sleeps as a row");

    // Nothing is met yet: a sleeper is not woken by a pass that changed nothing.
    let quiet = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert!(quiet.wakes.is_empty(), "{:?}", quiet.wakes);

    store
        .set_task_status(&run_id, "t1", TaskStatus::Completed)
        .expect("completing t1");
    let woken = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert_eq!(woken.wakes.len(), 1, "{:?}", woken.wakes);
    assert!(
        woken.wakes[0].reason.contains("completed"),
        "{:?}",
        woken.wakes[0].reason
    );
    assert_eq!(woken.wakes[0].attempt.status, AttemptStatus::Running);
}

#[test]
fn a_failed_dependency_wakes_the_sleeper_with_the_failure() {
    let scratch = Scratch::new("wake-fail");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    let worker = bind_worker(&mut store, &run_id, "builder");
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let attempt = first.starts[0].attempt.clone();
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Sleeping,
            "",
            5,
            &["t1".to_string()],
        )
        .expect("sleeping");
    store
        .set_worker_status(&worker, WorkerStatus::Sleeping, "")
        .expect("sleeping");

    store
        .set_task_status(&run_id, "t1", TaskStatus::Failed)
        .expect("t1 fails");
    let woken = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert_eq!(woken.wakes.len(), 1);
    assert!(
        woken.wakes[0].reason.contains("did not complete"),
        "a failure is reported, never silence: {:?}",
        woken.wakes[0].reason
    );
}

#[test]
fn a_cancelled_run_wakes_nobody() {
    let scratch = Scratch::new("cancel");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    let worker = bind_worker(&mut store, &run_id, "builder");
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let attempt = first.starts[0].attempt.clone();
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Sleeping,
            "",
            5,
            &["t1".to_string()],
        )
        .expect("sleeping");
    store
        .set_worker_status(&worker, WorkerStatus::Sleeping, "")
        .expect("sleeping");

    // Cancelling the run cancels the sleeper at once; there is no wake afterwards.
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Cancelled,
            "run cancelled",
            5,
            &[],
        )
        .expect("cancelling the attempt");
    store
        .set_worker_status(&worker, WorkerStatus::Failed, "")
        .expect("the worker is done");
    store
        .set_task_status(&run_id, "t1", TaskStatus::Cancelled)
        .expect("cancelling the task");

    let after = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert!(after.wakes.is_empty(), "{:?}", after.wakes);
    assert!(after.starts.is_empty());
    assert_eq!(after.finished, Some(RunOutcome::Completed));
}

#[test]
fn nothing_runnable_finishes_the_run() {
    let scratch = Scratch::new("finish");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    let worker = bind_worker(&mut store, &run_id, "builder");
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert!(first.finished.is_none(), "t1 is running");
    let attempt = &first.starts[0].attempt;
    store
        .finish_attempt(&attempt.id, AttemptStatus::Completed, "", 1, &[])
        .expect("completing the attempt");
    store
        .set_task_status(&run_id, "t1", TaskStatus::Completed)
        .expect("completing t1");
    store
        .set_worker_status(&worker, WorkerStatus::Done, "")
        .expect("the worker is done");

    let last = decide(&mut store, &run_id, &Limits::default()).expect("a final pass");
    assert_eq!(last.finished, Some(RunOutcome::Completed));
    assert!(last.starts.is_empty() && last.wakes.is_empty());
}

#[test]
fn a_failed_task_makes_the_run_fail_rather_than_complete() {
    let scratch = Scratch::new("failed");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    bind_worker(&mut store, &run_id, "builder");
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let attempt = &first.starts[0].attempt;
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Failed,
            "the model errored",
            0,
            &[],
        )
        .expect("failing the attempt");
    store
        .set_task_status(&run_id, "t1", TaskStatus::Failed)
        .expect("failing t1");
    store
        .set_worker_status(&first.starts[0].worker.id, WorkerStatus::Idle, "")
        .expect("an idle worker may retry");

    let last = decide(&mut store, &run_id, &Limits::default()).expect("a final pass");
    assert_eq!(last.finished, Some(RunOutcome::Failed));
}

#[test]
fn recovery_fails_interrupted_attempts_and_leaves_sleepers_alone() {
    let scratch = Scratch::new("recover");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "docs", &[], false);
    let builder = bind_worker(&mut store, &run_id, "builder");
    let docs = bind_worker(&mut store, &run_id, "docs");

    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let running = first.starts[0].attempt.clone();
    // A second attempt is sleeping, as a row: the restart must not invent a process
    // for it, nor cancel it.
    store
        .set_task_status(&run_id, "t2", TaskStatus::Running)
        .expect("running");
    let sleeping = store
        .start_attempt(&run_id, "t2", &docs, "session-docs", &[])
        .expect("a second attempt");
    store
        .finish_attempt(
            &sleeping.id,
            AttemptStatus::Sleeping,
            "",
            3,
            &["t1".to_string()],
        )
        .expect("sleeping");
    store
        .set_worker_status(&docs, WorkerStatus::Idle, "")
        .expect("the worker is idle");
    store
        .set_worker_status(&docs, WorkerStatus::Running, "")
        .expect("the worker runs its attempt");
    store
        .set_worker_status(&docs, WorkerStatus::Sleeping, "")
        .expect("sleeping worker");

    let recovery = crate::recover(&mut store, &run_id).expect("recovering");
    assert_eq!(recovery.interrupted, vec![running.id.clone()]);
    assert_eq!(recovery.sleeping, 1);
    assert_eq!(recovery.failed_tasks, vec!["t1".to_string()]);

    let failed = store.get_attempt(&running.id).unwrap().unwrap();
    assert_eq!(failed.status, AttemptStatus::Failed);
    assert!(
        failed
            .reason
            .contains("interrupted before this attempt finished")
    );
    assert!(
        failed.reason.contains("could repeat a write"),
        "…and says why it was not retried: {}",
        failed.reason
    );

    // The worker may take a *new* attempt; the task is failed, which is the decision.
    assert_eq!(
        store.get_worker(&builder).unwrap().unwrap().status,
        WorkerStatus::Idle
    );
    assert_eq!(
        store.get_task(&run_id, "t1").unwrap().unwrap().status,
        TaskStatus::Failed
    );
    // The sleeper is untouched: its wake condition is a row too.
    assert_eq!(
        store.get_attempt(&sleeping.id).unwrap().unwrap().status,
        AttemptStatus::Sleeping
    );
    assert_eq!(store.provider_in_flight(&run_id, "nvidia").unwrap(), 0);
    assert_eq!(
        store.get_worker(&docs).unwrap().unwrap().status,
        WorkerStatus::Sleeping
    );
}

#[test]
fn an_exclusive_task_first_blocks_later_tasks() {
    let scratch = Scratch::new("exclusive-first");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "verify", &[], true);
    add_task(&mut store, &run_id, "t2", 1, "builder", &[], false);
    bind_worker(&mut store, &run_id, "verify");
    bind_worker(&mut store, &run_id, "builder");

    // The exclusive task starts first.
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let started: Vec<&str> = first.starts.iter().map(|s| s.task.id.as_str()).collect();
    assert_eq!(started, vec!["t1"], "exclusive task goes first");

    // While it is running, everything else waits even though it is not exclusive.
    let second = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert!(
        second.starts.is_empty(),
        "nothing starts while exclusive holds"
    );
    assert!(
        second
            .blocked
            .iter()
            .any(|(task, holder)| task == "t2" && holder == "t1"),
        "the block names its holder: {:?}",
        second.blocked
    );
}

#[test]
fn two_ready_tasks_for_one_role_do_not_double_book() {
    let scratch = Scratch::new("same-role");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder", &[], false);
    bind_worker(&mut store, &run_id, "builder");

    // Only one of them starts in this pass.
    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let started: Vec<&str> = first.starts.iter().map(|s| s.task.id.as_str()).collect();
    assert_eq!(
        started.len(),
        1,
        "one role, one simultaneous task: {started:?}"
    );

    // The other is blocked because this pass already started a task on its worker.
    assert!(
        first
            .blocked
            .iter()
            .any(|(task, _)| task == if started[0] == "t1" { "t2" } else { "t1" }),
        "the unstarted task is blocked: {:?}",
        first.blocked
    );
}

#[test]
fn a_task_naming_an_agent_creates_a_worker_with_that_agent() {
    let scratch = Scratch::new("agent");
    let (mut store, run_id) = setup(&scratch);
    store
        .create_task(NewSwarmTask {
            run_id: &run_id,
            id: "t1",
            plan_index: 0,
            title: "review",
            brief: "do it",
            acceptance: &[],
            role: "reviewer",
            agent: "code-reviewer",
            provider: "",
            model: "",
            capability: "repo_readonly",
            write_scopes: &[],
            depends_on: &[],
            exclusive: false,
        })
        .expect("creating a task");

    decide(&mut store, &run_id, &Limits::default()).expect("a pass");

    // The profile is the worker's policy, so the row the attempt reads must carry it.
    let workers = store.list_workers(&run_id).expect("listing workers");
    assert_eq!(workers.len(), 1, "{workers:?}");
    assert_eq!(workers[0].agent, "code-reviewer");
}

#[test]
fn a_task_naming_a_provider_and_model_creates_its_worker_on_that_endpoint() {
    let scratch = Scratch::new("endpoint");
    let (mut store, run_id) = setup(&scratch);
    store
        .create_task(NewSwarmTask {
            run_id: &run_id,
            id: "t1",
            plan_index: 0,
            title: "review",
            brief: "do it",
            acceptance: &[],
            role: "reviewer",
            agent: "",
            provider: "openrouter",
            model: "cheap-model",
            capability: "repo_readonly",
            write_scopes: &[],
            depends_on: &[],
            exclusive: false,
        })
        .expect("creating a task");

    decide(&mut store, &run_id, &Limits::default()).expect("a pass");

    // The plan's per-task endpoint choice survives into the worker row, which is
    // what the attempt resolves its target from.
    let workers = store.list_workers(&run_id).expect("listing workers");
    assert_eq!(workers.len(), 1, "{workers:?}");
    assert_eq!(workers[0].provider, "openrouter");
    assert_eq!(workers[0].model, "cheap-model");
}

#[test]
fn a_failed_dependency_cancels_a_three_task_chain() {
    let scratch = Scratch::new("chain");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "docs", &["t1"], false);
    add_task(&mut store, &run_id, "t3", 2, "verify", &["t2"], false);
    bind_worker(&mut store, &run_id, "builder");
    bind_worker(&mut store, &run_id, "docs");
    bind_worker(&mut store, &run_id, "verify");

    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let started: Vec<&str> = first.starts.iter().map(|s| s.task.id.as_str()).collect();
    assert_eq!(started, vec!["t1"], "only t1 starts");

    // t1 fails; t2 and t3 must be cancelled without any of them running.
    let attempt = &first.starts[0].attempt;
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Failed,
            "the model errored",
            0,
            &[],
        )
        .expect("failing t1");
    store
        .set_task_status(&run_id, "t1", TaskStatus::Failed)
        .expect("failing t1");
    store
        .set_worker_status(&first.starts[0].worker.id, WorkerStatus::Idle, "")
        .expect("worker idle");

    let second = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let started: Vec<&str> = second.starts.iter().map(|s| s.task.id.as_str()).collect();
    assert!(
        started.is_empty(),
        "nothing starts after t1 fails: {started:?}"
    );

    let tasks = store.list_tasks(&run_id).expect("tasks");
    let by_id: std::collections::HashMap<_, _> =
        tasks.iter().map(|task| (&task.id[..], task)).collect();
    assert_eq!(by_id["t1"].status, TaskStatus::Failed);
    assert_eq!(by_id["t2"].status, TaskStatus::Cancelled);
    assert_eq!(by_id["t3"].status, TaskStatus::Cancelled);

    let run_fails = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert_eq!(run_fails.finished, Some(RunOutcome::Failed));
}

#[test]
fn a_sleeping_run_reports_waiting_not_completed() {
    let scratch = Scratch::new("sleeping");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder", &["t1"], false);
    bind_worker(&mut store, &run_id, "builder");

    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let attempt = first.starts[0].attempt.clone();
    store
        .finish_attempt(
            &attempt.id,
            AttemptStatus::Sleeping,
            "",
            5,
            &["t1".to_string()],
        )
        .expect("sleeping");
    store
        .set_worker_status(&first.starts[0].worker.id, WorkerStatus::Sleeping, "")
        .expect("sleeping worker");

    let after = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    assert!(
        after.finished.is_none(),
        "a sleeping run is not finished: {:?}",
        after.finished
    );
}

#[test]
fn recovery_runs_twice_without_repeating_or_occupying() {
    let scratch = Scratch::new("recover-twice");
    let (mut store, run_id) = setup(&scratch);
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    bind_worker(&mut store, &run_id, "builder");

    let first = decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let running = first.starts[0].attempt.clone();

    // First recovery fails the interrupted attempt.
    let recovery = crate::recover(&mut store, &run_id).expect("recovering once");
    assert_eq!(recovery.interrupted, vec![running.id.clone()]);
    assert_eq!(
        store.get_attempt(&running.id).unwrap().unwrap().status,
        AttemptStatus::Failed
    );
    assert_eq!(
        store.get_task(&run_id, "t1").unwrap().unwrap().status,
        TaskStatus::Failed
    );

    // Second recovery is idempotent: nothing running, nothing changes.
    let again = crate::recover(&mut store, &run_id).expect("recovering twice");
    assert!(
        again.interrupted.is_empty(),
        "no repeat: {:?}",
        again.interrupted
    );
    assert_eq!(
        store.get_attempt(&running.id).unwrap().unwrap().status,
        AttemptStatus::Failed
    );
    assert_eq!(store.provider_in_flight(&run_id, "nvidia").unwrap(), 0);
}
