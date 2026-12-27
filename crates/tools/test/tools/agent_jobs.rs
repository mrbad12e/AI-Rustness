use super::*;

use std::sync::{Arc, Mutex};
use std::time::Duration;

fn unique_owner(tag: &str) -> String {
    format!(
        "agent-test-{tag}-{}-{}",
        process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

fn ctx(owner: &str) -> ToolContext {
    ToolContext {
        owner: Some(owner.to_string()),
        ..ToolContext::default()
    }
}

fn poll_as(owner: &str, id: &str) -> Result<String, String> {
    execute_tool_in(
        "background_poll",
        &serde_json::json!({ "id": id }),
        &ctx(owner),
    )
}

fn kill_as(owner: &str, id: &str) -> Result<String, String> {
    execute_tool_in(
        "background_kill",
        &serde_json::json!({ "id": id }),
        &ctx(owner),
    )
}

fn cancel_flag() -> (AgentCancel, Arc<std::sync::atomic::AtomicBool>) {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let callback_flag = Arc::clone(&flag);
    (
        Arc::new(move || callback_flag.store(true, std::sync::atomic::Ordering::SeqCst)),
        flag,
    )
}

fn outcome(kind: AgentOutcomeKind, report: &str) -> AgentOutcome {
    AgentOutcome {
        kind,
        child_session_id: "child-session".to_string(),
        report: report.to_string(),
        stopped: (kind != AgentOutcomeKind::Completed).then(|| "stopped".to_string()),
    }
}

struct ListenerGuard;
impl Drop for ListenerGuard {
    fn drop(&mut self) {
        set_background_job_listener(None);
    }
}

#[test]
fn agent_job_lifecycle_poll_kill_and_stable_terminal_result() {
    let _guard = background_guard();
    let owner = unique_owner("lifecycle");
    let other = unique_owner("other");
    let (cancel, _flag) = cancel_flag();
    let id = reserve_agent_job(&owner, "explorer", cancel).expect("reserve");

    let start_list = list_background_jobs_for(&owner);
    assert_eq!(start_list.len(), 1);
    assert_eq!(start_list[0].kind, "agent");
    assert_eq!(start_list[0].label, "explorer");
    assert_eq!(start_list[0].status, "starting");
    let active = poll_as(&owner, &id).expect("poll active");
    assert!(active.contains(&id), "{active}");
    assert!(active.contains("agent explorer"), "{active}");
    assert!(active.contains("starting"), "{active}");
    let foreign = poll_as(&other, &id).expect_err("foreign poll must not reveal work");
    assert!(foreign.contains("no job"), "{foreign}");
    assert!(!foreign.contains("explorer"), "{foreign}");

    mark_agent_started(&owner, &id, "child-session");
    update_agent_progress(&owner, &id, 3);
    let running = poll_as(&owner, &id).expect("poll running");
    assert!(running.contains("running"), "{running}");
    assert!(running.contains("child-session"), "{running}");
    assert!(running.contains("3 tool call(s)"), "{running}");

    let (kill_cancel, killed) = cancel_flag();
    let kill_id = reserve_agent_job(&owner, "reviewer", kill_cancel).expect("reserve second");
    let first_kill = kill_as(&owner, &kill_id).expect("kill active");
    assert!(first_kill.contains("cancelling"), "{first_kill}");
    assert!(
        first_kill.contains("cancellation requested"),
        "{first_kill}"
    );
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));
    let repeat = kill_as(&owner, &kill_id).expect("repeat kill");
    assert!(repeat.contains("cleanup pending"), "{repeat}");
    assert!(
        kill_as(&other, &kill_id)
            .expect_err("foreign kill")
            .contains("no job")
    );
    // Cancellation requested before completion wins over a later success report.
    complete_agent_job(&owner, &kill_id, outcome(AgentOutcomeKind::Completed, "late success"));
    let cancelled = poll_as(&owner, &kill_id).expect("poll cancelled");
    assert!(cancelled.contains("cancelled"), "{cancelled}");
    assert!(
        cancelled.contains("[cancelled: cancellation was requested"),
        "{cancelled}"
    );
    assert_eq!(
        poll_as(&owner, &kill_id).expect("poll repeat"),
        cancelled,
        "terminal report must stay stable across repeated polls"
    );
    assert_eq!(
        kill_as(&owner, &kill_id).expect("kill terminal"),
        cancelled,
        "killing a terminal job reports its existing outcome"
    );
    complete_agent_job(&owner, &kill_id, outcome(AgentOutcomeKind::Failed, "duplicate"));
    assert_eq!(
        poll_as(&owner, &kill_id).expect("poll after duplicate"),
        cancelled,
        "duplicate terminal update must be ignored"
    );

    complete_agent_job(&owner, &id, outcome(AgentOutcomeKind::Completed, "verified answer"));
    let done = poll_as(&owner, &id).expect("poll terminal");
    assert!(done.contains("completed"), "{done}");
    assert!(done.contains("verified answer"), "{done}");
    assert_eq!(poll_as(&owner, &id).expect("poll repeat"), done);
    assert_eq!(kill_as(&owner, &id).expect("kill completed"), done);
    assert!(background_session_ids(&owner).contains(&id));
    assert!(background_session_ids(&other).is_empty());
    clear_background_session(&owner);
}

#[test]
fn agent_quotas_count_reservations_and_release_failed_launches() {
    let _guard = background_guard();
    let owner = unique_owner("quota");
    let owner_b = unique_owner("quota-b");
    let owner_c = unique_owner("quota-c");
    let (cancel_a, _) = cancel_flag();
    let (cancel_b, _) = cancel_flag();
    let (cancel_c, _) = cancel_flag();
    let first = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel_a)).expect("first");
    let second = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel_a)).expect("second");
    let refused = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel_a))
        .expect_err("owner cap must include reservations");
    assert!(refused.contains("limit 2"), "{refused}");
    assert!(refused.contains("background_poll"), "{refused}");
    // A failed launch releases its reservation, freeing the slot again.
    release_agent_reservation(&owner, &second);
    let replacement = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel_a))
        .expect("slot freed by failed launch");
    assert_ne!(replacement, second);

    // Process cap: owner A has two, owner B takes the remaining two, owner C is refused.
    let third = reserve_agent_job(&owner_b, "explorer", Arc::clone(&cancel_b)).expect("third");
    let fourth = reserve_agent_job(&owner_b, "explorer", Arc::clone(&cancel_b)).expect("fourth");
    let process_refused = reserve_agent_job(&owner_c, "explorer", Arc::clone(&cancel_c))
        .expect_err("process cap must count all owners and reservations");
    assert!(process_refused.contains("limit 4"), "{process_refused}");
    assert!(process_refused.contains("foreground"), "{process_refused}");

    complete_agent_job(&owner, &first, outcome(AgentOutcomeKind::Completed, "one"));
    complete_agent_job(&owner, &replacement, outcome(AgentOutcomeKind::Completed, "two"));
    complete_agent_job(&owner_b, &third, outcome(AgentOutcomeKind::Completed, "three"));
    complete_agent_job(&owner_b, &fourth, outcome(AgentOutcomeKind::Completed, "four"));
    clear_background_session(&owner);
    clear_background_session(&owner_b);
    clear_background_session(&owner_c);
}

#[test]
fn agent_terminal_notifications_ttl_and_eviction() {
    let _guard = background_guard();
    let _listener_guard = ListenerGuard;
    let messages = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&messages);
    set_background_job_listener(Some(Arc::new(move |message| {
        sink.lock().unwrap().push(message);
    })));
    let owner = unique_owner("retention");
    let (cancel, _) = cancel_flag();
    let id = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel)).expect("reserve");
    mark_agent_started(&owner, &id, "child-1");
    complete_agent_job(&owner, &id, outcome(AgentOutcomeKind::Completed, "done"));
    {
        let captured = messages.lock().unwrap();
        assert_eq!(captured.len(), 1, "{captured:?}");
        assert!(captured[0].contains("Background agent job"), "{:?}", captured[0]);
        assert!(captured[0].contains(&id), "{:?}", captured[0]);
        assert!(captured[0].contains("completed"), "{:?}", captured[0]);
    }
    let _ = poll_as(&owner, &id).expect("poll");
    let _ = list_background_jobs_for(&owner);
    assert_eq!(
        messages.lock().unwrap().len(),
        1,
        "terminal notification must fire once"
    );

    // TTL expiry requests cancellation through the registered callback.
    let (expire_cancel, expired) = cancel_flag();
    let expiring = reserve_agent_job(&owner, "reviewer", expire_cancel).expect("reserve expiring");
    mark_agent_started(&owner, &expiring, "child-2");
    crate::agent_jobs::test_backdate_started(&owner, &expiring, BACKGROUND_TTL + Duration::from_secs(1));
    let rows = list_background_jobs_for(&owner);
    let row = rows.iter().find(|row| row.id == expiring).expect("expiring visible");
    assert_eq!(row.status, "cancelling");
    assert!(expired.load(std::sync::atomic::Ordering::SeqCst));
    complete_agent_job(&owner, &expiring, outcome(AgentOutcomeKind::Completed, "too late"));
    let expired_report = poll_as(&owner, &expiring).expect("poll expired");
    assert!(expired_report.contains("cancelled"), "{expired_report}");
    assert!(expired_report.contains("cancelled: cancellation was requested"), "{expired_report}");

    // Terminal TTL removes the retained report; poll then gives the ordinary not-found answer.
    let terminal_expired = unique_owner("terminal-ttl");
    let (cancel_t, _) = cancel_flag();
    let gone = reserve_agent_job(&terminal_expired, "explorer", cancel_t).expect("reserve ttl");
    complete_agent_job(&terminal_expired, &gone, outcome(AgentOutcomeKind::Completed, "old"));
    crate::agent_jobs::test_backdate_terminal(
        &terminal_expired,
        &gone,
        AGENT_TERMINAL_TTL + Duration::from_secs(1),
    );
    assert!(list_background_jobs_for(&terminal_expired).is_empty());
    assert!(poll_as(&terminal_expired, &gone).unwrap_err().contains("no job"));
    clear_background_session(&terminal_expired);

    // Retention cap keeps the newest eight terminal results and evicts oldest first.
    let cap_owner = unique_owner("terminal-cap");
    let mut ids = Vec::new();
    for index in 0..(MAX_TERMINAL_AGENT_JOBS_PER_OWNER + 1) {
        let (cancel_c, _) = cancel_flag();
        let job = reserve_agent_job(&cap_owner, "explorer", cancel_c).expect("reserve cap");
        complete_agent_job(
            &cap_owner,
            &job,
            outcome(AgentOutcomeKind::Completed, &format!("result {index}")),
        );
        ids.push(job);
        std::thread::sleep(Duration::from_millis(2));
    }
    let retained = list_background_jobs_for(&cap_owner);
    assert_eq!(retained.len(), MAX_TERMINAL_AGENT_JOBS_PER_OWNER);
    assert!(
        !retained.iter().any(|row| row.id == ids[0]),
        "oldest terminal result should be evicted"
    );
    assert!(retained.iter().any(|row| row.id == *ids.last().unwrap()));
    clear_background_session(&cap_owner);
    clear_background_session(&owner);
}

#[test]
fn clearing_an_owner_cancels_hides_and_keeps_other_owners() {
    let _guard = background_guard();
    let _listener_guard = ListenerGuard;
    let messages = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&messages);
    set_background_job_listener(Some(Arc::new(move |message| {
        sink.lock().unwrap().push(message);
    })));
    let owner = unique_owner("clear");
    let other = unique_owner("clear-other");
    let (cancel_a, flag_a) = cancel_flag();
    let (cancel_b, flag_b) = cancel_flag();
    let (cancel_o, _flag_o) = cancel_flag();
    let a = reserve_agent_job(&owner, "explorer", cancel_a).expect("a");
    let b = reserve_agent_job(&owner, "reviewer", cancel_b).expect("b");
    let o = reserve_agent_job(&other, "explorer", cancel_o).expect("other");
    mark_agent_started(&owner, &a, "child-a");

    clear_background_session(&owner);
    assert!(flag_a.load(std::sync::atomic::Ordering::SeqCst));
    assert!(flag_b.load(std::sync::atomic::Ordering::SeqCst));
    assert!(list_background_jobs_for(&owner).is_empty());
    assert!(background_session_ids(&owner).is_empty());
    assert!(poll_as(&owner, &a).unwrap_err().contains("no job"));
    assert!(kill_as(&owner, &a).unwrap_err().contains("no job"));
    assert!(
        execute_tool_in("background_poll", &serde_json::json!({}), &ctx(&owner))
            .expect("list")
            .contains("No background jobs")
    );
    // The other owner's live job is untouched.
    let other_poll = poll_as(&other, &o).expect("other still visible");
    assert!(other_poll.contains(&o), "{other_poll}");
    assert!(list_background_jobs_for(&other).len() == 1);

    // Hidden active jobs still count for quota until the worker actually finishes.
    let (cancel_c, _) = cancel_flag();
    assert!(
        reserve_agent_job(&owner, "explorer", cancel_c)
            .expect_err("hidden active jobs must still count")
            .contains("limit 2")
    );
    // A late terminal update cannot recreate a cleared entry or notify about it.
    complete_agent_job(&owner, &a, outcome(AgentOutcomeKind::Completed, "late hidden"));
    assert!(list_background_jobs_for(&owner).is_empty());
    assert!(messages.lock().unwrap().iter().all(|m| !m.contains(&a)));
    complete_agent_job(&owner, &b, outcome(AgentOutcomeKind::Completed, "late hidden b"));
    assert!(list_background_jobs_for(&owner).is_empty());
    let _ = list_background_jobs_for(&other);
    let other_done = poll_as(&other, &o).expect("other poll");
    assert!(other_done.contains("starting"), "{other_done}");
    // The other owner still completes and notifies normally.
    complete_agent_job(&other, &o, outcome(AgentOutcomeKind::Completed, "other done"));
    let final_other = poll_as(&other, &o).expect("other terminal");
    assert!(final_other.contains("other done"), "{final_other}");
    assert_eq!(messages.lock().unwrap().len(), 1);
    assert!(messages.lock().unwrap()[0].contains(&o));
    clear_background_session(&other);
}

#[test]
fn shell_listing_carries_kind_and_stays_separate_from_agent_quotas() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    let scratch = temp_dir("agent-shell-listing");
    let owner = unique_owner("shell-list");
    let other = unique_owner("shell-list-other");
    let log = scratch.join("shell.log").to_string_lossy().to_string();
    let started = execute_tool_in(
        "background_exec",
        &serde_json::json!({ "command": "echo shell-listing-output", "log": log }),
        &ctx(&owner),
    )
    .expect("start shell");
    let shell_id = id_from_started(&started);
    assert!(shell_id.starts_with("bg"), "{shell_id}");

    // Agent slots are separate from the shell job quota.
    let (cancel, _) = cancel_flag();
    let first = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel)).expect("agent one");
    let second = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel)).expect("agent two");
    let _ = reserve_agent_job(&owner, "explorer", Arc::clone(&cancel))
        .expect_err("owner agent cap");
    let log_again = scratch.join("shell2.log").to_string_lossy().to_string();
    let started_again = execute_tool_in(
        "background_exec",
        &serde_json::json!({ "command": "echo second", "log": log_again }),
        &ctx(&owner),
    )
    .expect("shell quota stays separate from agent cap");
    let shell_two = id_from_started(&started_again);

    let listing = execute_tool_in("background_poll", &serde_json::json!({}), &ctx(&owner))
        .expect("list shell and agent jobs");
    assert!(listing.contains("shell"), "{listing}");
    assert!(listing.contains("agent explorer"), "{listing}");
    assert!(listing.contains(&shell_id), "{listing}");
    assert!(listing.contains(&first), "{listing}");
    let rows = list_background_jobs_for(&owner);
    assert!(rows.iter().any(|row| row.kind == "shell" && row.id == shell_id));
    assert!(rows.iter().any(|row| row.kind == "agent" && row.id == first));
    assert!(list_background_jobs_for(&other).is_empty());
    assert!(poll_as(&other, &first).unwrap_err().contains("no job"));

    // Stop every shell job we started and finish the agents; then clear.
    for id in [&shell_id, &shell_two] {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let report = execute_tool_in(
                "background_poll",
                &serde_json::json!({ "id": id }),
                &ctx(&owner),
            )
            .expect("poll shell");
            if report.contains("exited") || report.contains("killed") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "shell did not settle: {report}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = kill_as(&owner, &shell_id);
    complete_agent_job(&owner, &first, outcome(AgentOutcomeKind::Completed, "a"));
    complete_agent_job(&owner, &second, outcome(AgentOutcomeKind::Completed, "b"));
    clear_background_session(&owner);
}
