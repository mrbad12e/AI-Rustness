use super::*;
use crate::subagent::{PromptSample, RequestMetrics};
use std::time::Duration;

#[test]
fn hidden_streamed_reasoning_counts_without_exposing_text() {
    let mut session = parent_session(vec![]);
    session.model = "nvidia/nemotron-3.5-super-vl-120b-a12b".into();
    let mut options = SessionOptions::default();
    options.set_effort("off").unwrap();
    struct Hidden;
    impl ChatObserver for Hidden {
        fn thinking_delta(&mut self, _: &str) {
            panic!("thinking off must suppress observer output");
        }
    }
    let mut observer = Hidden;
    let mut stream = crate::dialect::openai::wire().streamer(false, &mut observer);
    stream
        .payload(r#"{"choices":[{"delta":{"reasoning":"ø🦀"}}]}"#)
        .unwrap();
    stream
        .payload(r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":7}}"#)
        .unwrap();
    stream
        .payload(r#"{"choices":[],"usage":{"completion_tokens_details":{"reasoning_tokens":3}}}"#)
        .unwrap();
    let (msg, streamed) = stream.finish();
    assert!(!streamed.reasoning);
    let mut metrics = RequestMetrics::default();
    metrics.record(
        &session,
        msg.reasoning_content.as_deref(),
        streamed.usage,
        PromptSample::default(),
        0,
    );
    session.model = "other".into();
    metrics.record(&session, None, None, PromptSample::default(), 0);
    let summary = metrics.summary(&options, Duration::from_millis(1500));
    assert!(summary.contains("adapter: Nemotron35,Legacy; effort: off; duration: 1.50s"));
    assert!(summary.contains("completed requests: 2; reasoning chars: 2"));
    assert!(
        summary.contains("tokens in/out: 10/7 (1/2 replies); reasoning tokens: 3 (1/2 replies)")
    );
    assert!(!summary.contains("ø🦀"));
    assert!(metrics.unexpected_reasoning(&options));
    options.set_effort("low").unwrap();
    assert!(!metrics.unexpected_reasoning(&options));
}

#[test]
fn reported_reasoning_is_independent_of_visible_text_and_billing() {
    let session = parent_session(vec![]);
    let mut options = SessionOptions::default();
    options.set_effort("off").unwrap();
    let mut metrics = RequestMetrics::default();
    let empty = metrics.summary(&options, Duration::ZERO);
    assert!(empty.contains("tokens in/out: N/A; reasoning tokens: N/A"));
    for tokens in [0, 3] {
        let body = json!({"choices":[{"message":{"role":"assistant","content":"ok"}}],
            "usage":{"prompt_tokens":10,"completion_tokens":5,
                "completion_tokens_details":{"reasoning_tokens":tokens}}});
        let (_, usage) = crate::dialect::openai::decode(&body.to_string()).unwrap();
        assert_eq!(usage.unwrap().total(), 15);
        metrics.record(&session, None, usage, PromptSample::default(), 0);
        assert_eq!(metrics.unexpected_reasoning(&options), tokens > 0);
        assert!(
            metrics
                .summary(&options, Duration::ZERO)
                .contains(&format!("reasoning tokens: {tokens}\n"))
        );
    }
    let mut text_only = RequestMetrics::default();
    text_only.record(&session, Some("x"), None, PromptSample::default(), 0);
    assert!(text_only.unexpected_reasoning(&options));
}

#[test]
fn prompt_estimates_sum_repeated_sections_and_track_history_growth() {
    use chat_protocol::{ChatMessage, Role};
    let session = parent_session(vec![]);
    let mut messages = vec![
        ChatMessage::new(Role::SYSTEM, "abcdefghNOTES123"),
        ChatMessage::new(Role::USER, "task"),
    ];
    let body = json!({"tools":[{"name":"read_file"}]});
    let schema_tokens = body["tools"].to_string().chars().count() / 4;
    let mut metrics = RequestMetrics::default();
    for (calls, result) in [(2, "abcd"), (0, "efgh")] {
        let sample = PromptSample::measure(&messages, "more", &body, 8);
        metrics.record(&session, None, None, sample, calls);
        messages.push(ChatMessage::tool_result("id", result));
    }
    let summary = metrics.summary(&SessionOptions::default(), Duration::ZERO);
    assert!(
        summary.contains(&format!(
            "prompt token estimates (sum): instructions 14; notes 4; tool schemas {}; \
         history 15 (first 5 → last 10); tool calls per reply: [2, 0]",
            schema_tokens * 2,
        )),
        "{summary}"
    );
    assert!(!summary.contains("NOTES123"));
}

#[test]
fn a_report_names_the_session_and_carries_the_answer() {
    let report = SubagentReport {
        diagnostics: "adapter: Legacy; effort: low".to_string(),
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
    assert!(text.contains("adapter: Legacy; effort: low"));
    assert!(text.ends_with("Found three call sites."));
}

#[test]
fn an_empty_answer_says_so_instead_of_looking_blank() {
    let report = SubagentReport {
        diagnostics: String::new(),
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
        diagnostics: String::new(),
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
    assert!(
        caveat < answer,
        "the caveat must come before the answer: {text}"
    );
}

#[test]
fn a_stopped_run_reports_its_caveat_before_the_answer() {
    let report = SubagentReport {
        diagnostics: String::new(),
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
    assert!(
        caveat < answer,
        "the caveat must come before the answer: {text}"
    );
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
        diagnostics: String::new(),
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
        diagnostics: String::new(),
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
    assert!(
        !text.contains("[retryable:"),
        "do not retry a user's Esc: {text}"
    );
}

// ------------------------------------------------- the established-notes digest
