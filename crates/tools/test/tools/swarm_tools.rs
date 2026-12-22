use super::*;

/// A run in the knowledge database, plus the two sessions that can address it.
///
/// The knowledge database is a `OnceLock`, so a run created here outlives the test;
/// every test uses its own ids and asserts on its own messages only.
/// A time-ordered id without adding `uuid` to this crate: the store's own clock is
/// the same source the coordinator uses, and the tests only need uniqueness.
fn unique_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:032x}{n:04x}")
}

fn swarm_run() -> (store::Store, String, String, String) {
    let path = knowledge_db();
    let mut store = store::Store::open(path).expect("opening the knowledge database");
    let run_id = unique_id();
    let owner = format!("human-{run_id}");
    let orchestrator = format!("orch-{run_id}");
    store
        .create_run(
            &run_id,
            &owner,
            &orchestrator,
            "/tmp/project",
            store::SwarmStatus::Active,
            1,
        )
        .expect("creating a run");
    (store, run_id, orchestrator, owner)
}

fn worker_scope(orchestrator: &str) -> SwarmSession {
    SwarmSession {
        session_id: format!("worker-{}", orchestrator),
        parent_id: orchestrator.to_string(),
        agent: "swarm-worker:explorer".to_string(),
    }
}

#[test]
fn the_mailbox_tools_are_offered_and_a_worker_gets_only_send() {
    let names: Vec<&str> = tools().iter().map(ToolSpec::builtin_name).collect();
    assert!(names.contains(&"mailbox_send"), "{names:?}");
    assert!(names.contains(&"mailbox_recv"), "{names:?}");

    // A worker reports and never reads: `recv` would let it read its peers' mail.
    let worker = worker_tools(&names);
    assert!(worker.contains(&"mailbox_send"), "{worker:?}");
    assert!(!worker.contains(&"mailbox_recv"), "{worker:?}");
    assert!(!worker.contains(&"subagent"), "{worker:?}");
    // The knowledge tools stay, because a worker's findings still go through notes.
    assert!(worker.contains(&"note_add"), "{worker:?}");
}

#[test]
fn a_worker_report_reaches_the_orchestrators_mailbox() {
    let (_store, run_id, orchestrator, _owner) = swarm_run();

    // A worker sends: the sender identity comes from its session, not its arguments.
    let sent = with_swarm_scope(Some(&worker_scope(&orchestrator)), || {
        execute_tool(
            "mailbox_send",
            &serde_json::json!({
                "body": "the parser has three entry points",
                "subject": "parser call sites",
                "kind": "report"
            }),
        )
    })
    .expect("a worker may report");
    assert!(sent.contains("Sent to the orchestrator"), "{sent}");

    // The orchestrator reads: the body, the sender's role and the sequence are all
    // present, because a report with no attribution is not actionable.
    let read = with_swarm_scope(
        Some(&SwarmSession {
            session_id: orchestrator.clone(),
            parent_id: String::new(),
            agent: "swarm-god".to_string(),
        }),
        || execute_tool("mailbox_recv", &serde_json::json!({})),
    )
    .expect("the orchestrator may read");
    assert!(read.contains("from worker:explorer"), "{read}");
    assert!(read.contains("parser call sites"), "{read}");
    assert!(read.contains("the parser has three entry points"), "{read}");

    // A second read is empty: the cursor advanced, so nothing is re-served.
    let again = with_swarm_scope(
        Some(&SwarmSession {
            session_id: orchestrator.clone(),
            parent_id: String::new(),
            agent: "swarm-god".to_string(),
        }),
        || execute_tool("mailbox_recv", &serde_json::json!({})),
    )
    .expect("an empty mailbox is not an error");
    assert!(again.contains("Nothing new"), "{again}");
    assert!(!again.contains("three entry points"), "{again}");

    let _ = run_id;
}

#[test]
fn a_worker_cannot_read_the_mailbox() {
    let (_store, _run_id, orchestrator, _owner) = swarm_run();
    // The tool list withholds it; the dispatch refuses it anyway, because a stale
    // transcript can name a tool that a config change removed.
    let error = with_swarm_scope(Some(&worker_scope(&orchestrator)), || {
        execute_tool("mailbox_recv", &serde_json::json!({}))
    })
    .expect_err("a worker must not read the run mailbox");
    assert!(error.contains("only the run's orchestrator"), "{error}");
}

#[test]
fn the_mailbox_outside_a_run_says_so() {
    knowledge_db();
    // No scope at all: an ordinary session, which has no run to address.
    let error = execute_tool("mailbox_send", &serde_json::json!({"body": "hi"}))
        .expect_err("no run to send into");
    assert!(error.contains("no session context"), "{error}");

    // A scope whose session is in no run: the message must name the situation rather
    // than report an empty mailbox, which a model cannot tell from a real empty one.
    let stranger = SwarmSession {
        session_id: "some-ordinary-session".to_string(),
        parent_id: String::new(),
        agent: String::new(),
    };
    let error = with_swarm_scope(Some(&stranger), || {
        execute_tool("mailbox_recv", &serde_json::json!({}))
    })
    .expect_err("an ordinary session is not part of a run");
    assert!(error.contains("not part of a swarm run"), "{error}");
}

#[test]
fn a_worker_cannot_address_another_run() {
    let (_store, _run_id, orchestrator, _owner) = swarm_run();
    // The run is resolved from the session, so an argument cannot pick a different
    // one — there is no `run` argument to try. `to` names a role, and a role in a
    // foreign run is unreachable by construction.
    let sent = with_swarm_scope(Some(&worker_scope(&orchestrator)), || {
        execute_tool(
            "mailbox_send",
            &serde_json::json!({"body": "peer note", "to": "reviewer"}),
        )
    })
    .expect("addressing a peer role is allowed");
    assert!(sent.contains("worker 'reviewer'"), "{sent}");
}

#[test]
fn spawn_records_a_request_and_never_assigns_work() {
    let path = knowledge_db();
    let mut store = store::Store::open(path).expect("opening the knowledge database");
    // `spawn` defaults to the orchestrator's provider, so the run must point at a real
    // session row: cost and failure attribution follow that row.
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "nvidia",
            base_url: "http://127.0.0.1:1",
            model: "m1",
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
    let run_id = unique_id();
    store
        .create_run(
            &run_id,
            "human",
            &orchestrator.id,
            "/tmp/project",
            store::SwarmStatus::Active,
            1,
        )
        .expect("creating a run");
    let session = SwarmSession {
        session_id: orchestrator.id.clone(),
        parent_id: String::new(),
        agent: "swarm-god".to_string(),
    };
    let replied = with_swarm_scope(Some(&session), || {
        execute_tool("spawn", &serde_json::json!({"role": "builder"}))
    })
    .expect("the orchestrator may ask for a worker");
    assert!(replied.contains("queued"), "{replied}");
    assert!(replied.contains("does not take a task"), "{replied}");

    // The row exists and is queued with no session: the scheduler, not the tool,
    // creates the worker's session.
    let worker = store
        .worker_for_role(&run_id, "builder")
        .expect("reading the worker")
        .expect("the worker row exists");
    assert_eq!(worker.provider, "nvidia");
    assert_eq!(worker.session_id, "");
    assert_eq!(worker.status, store::WorkerStatus::Queued);

    // Asking twice is the same worker, not a second one for one role.
    let again = with_swarm_scope(Some(&session), || {
        execute_tool("spawn", &serde_json::json!({"role": "builder"}))
    })
    .expect("a second request is idempotent");
    assert!(again.contains("queued"), "{again}");
    assert_eq!(
        store.list_workers(&run_id).expect("listing workers").len(),
        1
    );
}

#[test]
fn a_worker_cannot_spawn_and_a_role_must_be_a_label() {
    let (_store, _run_id, orchestrator, _owner) = swarm_run();
    let error = with_swarm_scope(Some(&worker_scope(&orchestrator)), || {
        execute_tool("spawn", &serde_json::json!({"role": "builder"}))
    })
    .expect_err("a worker must not spawn");
    assert!(error.contains("only the run's orchestrator"), "{error}");

    let error = with_swarm_scope(
        Some(&SwarmSession {
            session_id: orchestrator.clone(),
            parent_id: String::new(),
            agent: "swarm-god".to_string(),
        }),
        || execute_tool("spawn", &serde_json::json!({"role": "../escape"})),
    )
    .expect_err("a role is a label");
    assert!(error.contains("role must be"), "{error}");
}

/// `spawn` runs inside the orchestrator's own turn, reading its session row to
/// default the provider. That read must leave the in-flight tool round alone.
///
/// Regression: `load_session` repaired the live transcript, inventing results for
/// the calls still running at the `seq`s the turn was about to write. The real
/// results then failed `UNIQUE (session_id, seq)` and the turn aborted, leaving
/// only "interrupted before the tool result was saved" in the transcript.
#[test]
fn spawn_in_a_live_turn_leaves_the_round_to_the_turn() {
    let path = knowledge_db();
    let mut store = store::Store::open(path).expect("opening the knowledge database");
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "nvidia",
            base_url: "http://127.0.0.1:1",
            model: "m1",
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
    let run_id = unique_id();
    store
        .create_run(
            &run_id,
            "human",
            &orchestrator.id,
            "/tmp/project",
            store::SwarmStatus::Active,
            1,
        )
        .expect("creating a run");

    // The transcript a live turn has at the moment its tools run: an assistant
    // message with the calls and no results yet.
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"spawn","arguments":"{}"}},{"id":"c2","type":"function","function":{"name":"list_subagents","arguments":"{}"}}]"#;
    store
        .append_message(
            &orchestrator.id,
            1,
            &store::NewMessage::assistant(None, Some(calls), None),
        )
        .expect("recording the assistant tool calls");

    let session = SwarmSession {
        session_id: orchestrator.id.clone(),
        parent_id: String::new(),
        agent: "swarm-god".to_string(),
    };
    with_swarm_scope(Some(&session), || {
        execute_tool("spawn", &serde_json::json!({"role": "tester"}))
    })
    .expect("the orchestrator may ask for a worker");

    // The turn still owns seq 2 and 3, so its own results are writable.
    store
        .append_message(
            &orchestrator.id,
            2,
            &store::NewMessage::tool("c1", "spawn", "[tool result: spawn]\nqueued", false),
        )
        .expect("the spawn result belongs to the live turn");
    store
        .append_message(
            &orchestrator.id,
            3,
            &store::NewMessage::tool(
                "c2",
                "list_subagents",
                "[tool result: list_subagents]\nnone",
                false,
            ),
        )
        .expect("the list_subagents result belongs to the live turn");

    let loaded = store
        .load_session(&orchestrator.id)
        .expect("loading the transcript");
    assert_eq!(loaded.messages.len(), 4);
    assert!(
        loaded.messages.iter().all(|message| !message.is_error),
        "{:?}",
        loaded.messages
    );
}

#[test]
fn a_finished_run_cannot_spawn_a_worker_nothing_would_start() {
    let path = knowledge_db();
    let mut store = store::Store::open(path).expect("opening the knowledge database");
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "nvidia",
            base_url: "http://127.0.0.1:1",
            model: "m1",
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
    let run_id = unique_id();
    store
        .create_run(
            &run_id,
            "human",
            &orchestrator.id,
            "/tmp/project",
            store::SwarmStatus::Cancelled,
            1,
        )
        .expect("creating a cancelled run");
    let session = SwarmSession {
        session_id: orchestrator.id.clone(),
        parent_id: String::new(),
        agent: "swarm-god".to_string(),
    };
    let error = with_swarm_scope(Some(&session), || {
        execute_tool("spawn", &serde_json::json!({"role": "tester"}))
    })
    .expect_err("a cancelled run has no scheduler left");
    assert!(error.contains("already ended"), "{error}");
    assert!(
        store
            .worker_for_role(&run_id, "tester")
            .expect("reading the worker")
            .is_none(),
        "a refused spawn must not leave a queued row behind"
    );
}
