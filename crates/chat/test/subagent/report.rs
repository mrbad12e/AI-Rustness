use super::*;

#[test]
fn a_report_names_the_session_and_carries_the_answer() {
    let report = SubagentReport {
        session_id: "0199-abc".to_string(),
        agent: "explorer".to_string(),
        model: "model-b".to_string(),
        provider: "other".to_string(),
        answer: "Found three call sites.".to_string(),
        steps: 4,
        cancelled: false,
        stopped: None,
        run_notes: vec![],
        run_note_total: 0,
    };
    let text = report.to_tool_text();
    assert!(text.contains("sub-agent 'explorer'"));
    assert!(text.contains("4 tool call(s)"));
    assert!(!text.contains("24"));
    assert!(text.contains("other/model-b"));
    // The child's session is the evidence for the answer, so it is in the report.
    assert!(text.contains("0199-abc"));
    assert!(text.ends_with("Found three call sites."));
}


#[test]
fn an_empty_answer_says_so_instead_of_looking_blank() {
    let report = SubagentReport {
        session_id: "s".to_string(),
        agent: String::new(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: String::new(),
        steps: 0,
        cancelled: false,
        stopped: None,
        run_notes: vec![],
        run_note_total: 0,
    };
    let text = report.to_tool_text();
    assert!(text.contains("a sub-agent"));
    assert!(text.contains("no final message"));
}


#[test]
fn a_cancelled_run_reports_cancelled_before_the_answer() {
    let report = SubagentReport {
        session_id: "s".to_string(),
        agent: "explorer".to_string(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: "partial".to_string(),
        steps: 3,
        cancelled: true,
        stopped: None,
        run_notes: vec![],
        run_note_total: 0,
    };
    let text = report.to_tool_text();
    assert!(text.contains("cancelled by the user"));
    let caveat = text.find("[stopped:").expect("caveat");
    let answer = text.find("partial").expect("answer");
    assert!(caveat < answer, "the caveat must come before the answer: {text}");
}


#[test]
fn a_stopped_run_reports_its_caveat_before_the_answer() {
    let report = SubagentReport {
        session_id: "s".to_string(),
        agent: "explorer".to_string(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: "partial".to_string(),
        steps: 30,
        cancelled: false,
        stopped: Some("provider failed".to_string()),
        run_notes: vec![],
        run_note_total: 0,
    };
    let text = report.to_tool_text();
    let caveat = text.find("[stopped: provider failed]").expect("caveat");
    let answer = text.find("partial").expect("answer");
    assert!(caveat < answer, "the caveat must come before the answer: {text}");
    // A permanent-looking reason must not tell the parent to burn another turn.
    assert!(
        !text.contains("[retryable:"),
        "a non-transient stop must not invite a retry: {text}"
    );
}


/// A rate limit is the common way a delegation stops early, and the parent model
/// has no other way to know that trying again is reasonable. Left unsaid, a `429`
/// reads like a permanent failure and the work is silently dropped.
#[test]
fn a_throttled_run_tells_the_parent_it_is_worth_another_attempt() {
    let report = SubagentReport {
        session_id: "s".to_string(),
        agent: "explorer".to_string(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: String::new(),
        steps: 0,
        cancelled: false,
        stopped: Some(
            "HTTP error 429 Too Many Requests: {\"status\":429,\"title\":\"Too Many Requests\"}"
                .to_string(),
        ),
        run_notes: vec![],
        run_note_total: 0,
    };
    let text = report.to_tool_text();
    assert!(
        text.contains("[stopped: HTTP error 429"),
        "the reason still comes first: {text}"
    );
    let retryable = text.find("[retryable:").expect("a 429 must invite a retry");
    let stopped = text.find("[stopped:").expect("caveat");
    assert!(stopped < retryable, "the reason, then the advice: {text}");
    assert!(
        text.contains("Re-issue the same `subagent` call"),
        "the advice must name the action: {text}"
    );
}


/// A cancelled run is not retryable advice: the user asked for it to stop.
#[test]
fn a_cancelled_run_never_invites_a_retry() {
    let report = SubagentReport {
        session_id: "s".to_string(),
        agent: "explorer".to_string(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: "partial".to_string(),
        steps: 3,
        cancelled: true,
        // A cancellation's own "failure" is the cancellation itself; even if it
        // looked transient, the user's intent outranks the retry advice.
        stopped: Some("HTTP error 429 Too Many Requests".to_string()),
        run_notes: vec![],
        run_note_total: 0,
    };
    let text = report.to_tool_text();
    assert!(text.contains("cancelled by the user"), "{text}");
    assert!(!text.contains("[retryable:"), "do not retry a user's Esc: {text}");
}

// ------------------------------------------------- the established-notes digest


