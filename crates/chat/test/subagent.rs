//! Unit tests for the `subagent` feature.
//!
//! Everything here is offline: the parts worth pinning are the decisions (which
//! tools a child gets, which rules bound it, how the depth counter behaves, what
//! the parent reads back), not the HTTP request itself.

use super::*;
use crate::subagent::{compose_subagent_prompt, deeper, tool_spec, DelegationObserver};
use permissions::Rule;
use serde_json::json;
use std::sync::{Arc, Mutex};

fn parent_session(permissions: Vec<Rule>) -> store::Session {
    store::Session {
        id: "parent-session".to_string(),
        title: String::new(),
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        model: "model-a".to_string(),
        cwd: "/tmp".to_string(),
        system_prompt: "You are a test.".to_string(),
        options_json: "{}".to_string(),
        context_summary: String::new(),
        compacted_until: -1,
        context_window: 0,
        permissions,
        sandbox_grants: vec![],
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

// --------------------------------------------------------------- the request

#[test]
fn a_task_is_required_and_blank_fields_are_ignored() {
    let parsed = SubagentRequest::parse(&json!({"task": "  survey the crate  "})).unwrap();
    assert_eq!(parsed.task, "survey the crate");
    assert_eq!(parsed.agent, "");
    assert_eq!(parsed.model, None);
    assert_eq!(parsed.provider, None);

    // A delegation with no prompt would start a session that knows only its own
    // instructions, so it is an error the model can read and fix.
    let error = SubagentRequest::parse(&json!({"agent": "explorer"})).unwrap_err();
    assert!(format!("{error:#}").contains("'task' is required"));

    // An empty string is the same as an absent field, not a name to look up.
    let parsed = SubagentRequest::parse(&json!({
        "task": "t",
        "agent": "  ",
        "model": "",
        "provider": "",
    }))
    .unwrap();
    assert_eq!(parsed.agent, "");
    assert_eq!(parsed.model, None);
    assert_eq!(parsed.provider, None);
}

#[test]
fn general_is_spelled_no_persona() {
    // The tool description says to omit `agent` or use `general`; treating that
    // literally would fail with "no agent called general".
    for spelling in ["general", "General", " general "] {
        let parsed = SubagentRequest::parse(&json!({"task": "t", "agent": spelling})).unwrap();
        assert_eq!(parsed.agent, "", "{spelling}");
    }
    let parsed = SubagentRequest::parse(&json!({"task": "t", "agent": "explorer"})).unwrap();
    assert_eq!(parsed.agent, "explorer");
}

// ------------------------------------------------------------ the step count

#[test]
fn the_step_counter_counts_without_a_cap() {
    // Delegation is no longer capped: a long exploration must be able to run
    // past any fixed number of calls. The counter is report metadata only.
    let mut counter = StepCounter::default();
    for _ in 0..200 {
        counter.record();
    }
    assert_eq!(counter.steps(), 200);
}

// ---------------------------------------------------------------- the depth

#[test]
fn depth_counts_nesting_and_is_restored() {
    assert_eq!(current_depth(), 0);
    let inside = deeper(|depth| {
        assert_eq!(depth, 1);
        assert_eq!(current_depth(), 1);
        deeper(|inner| {
            assert_eq!(inner, 2);
            inner
        })
    });
    assert_eq!(inside, 2);
    // Back to zero for the next turn on this thread.
    assert_eq!(current_depth(), 0);
}

#[test]
fn a_panic_still_restores_the_depth() {
    // A panicking sub-agent must not leave the parent looking like a child, or
    // the parent's *next* delegation would be refused as too deep.
    let outcome = std::panic::catch_unwind(|| deeper(|_| panic!("boom")));
    assert!(outcome.is_err());
    assert_eq!(current_depth(), 0);
}

#[test]
fn a_child_may_not_delegate_again() {
    // The tool list a child is offered has no `subagent` in it, which is the real
    // guard; the depth constant is the backstop.
    let tools = tools::subagent_tools(&["subagent", "read_file", "bash"]);
    assert!(!tools.contains(&"subagent"));
    assert!(tools.contains(&"read_file"));
    assert!(tools.contains(&"bash"));
    assert_eq!(MAX_SUBAGENT_DEPTH, 1);
}

// --------------------------------------------------------------- the reports

#[test]
fn a_report_names_the_session_and_carries_the_answer() {
    let report = SubagentReport {
        session_id: "0199-abc".to_string(),
        agent: "explorer".to_string(),
        model: "model-b".to_string(),
        provider: "other".to_string(),
        answer: "Found three call sites.".to_string(),
        steps: 4,
        stopped: None,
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
        stopped: None,
    };
    let text = report.to_tool_text();
    assert!(text.contains("a sub-agent"));
    assert!(text.contains("no final message"));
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
        stopped: Some("provider failed".to_string()),
    };
    let text = report.to_tool_text();
    let caveat = text.find("[stopped: provider failed]").expect("caveat");
    let answer = text.find("partial").expect("answer");
    assert!(caveat < answer, "the caveat must come before the answer: {text}");
}

// ------------------------------------------------------------------ the prompt

#[test]
fn the_child_prompt_frames_the_run_and_names_its_tools() {
    let parent = parent_session(vec![]);
    let target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        agent: "explorer".to_string(),
        system_prompt: "You explore code.".to_string(),
        permissions: vec![],
    };
    let request = SubagentRequest::parse(&json!({"task": "find the parser"})).unwrap();
    let prompt = compose_subagent_prompt(&parent, &target, &["read_file", "grep"], &request);

    // The persona comes first, as the child's own instructions.
    assert!(prompt.starts_with("You explore code."));
    assert!(prompt.contains("sub-agent for the session parent-session"));
    // The task is restated, and the tool list is spelled out.
    assert!(prompt.contains("find the parser"));
    assert!(prompt.contains("read_file, grep"));
    // Two things the child must be told because nobody is watching it.
    assert!(prompt.contains("Do not ask questions"));
    assert!(prompt.contains("Your last message is your entire report"));
    assert!(prompt.contains("Do not try to delegate further"));
}

#[test]
fn a_persona_less_child_gets_a_standalone_prompt() {
    let parent = parent_session(vec![]);
    let target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        agent: String::new(),
        system_prompt: String::new(),
        permissions: vec![],
    };
    let request = SubagentRequest::parse(&json!({"task": "t"})).unwrap();
    let prompt = compose_subagent_prompt(&parent, &target, &["read_file"], &request);
    // Without an agent there is still an identity, not an empty system prompt.
    assert!(prompt.starts_with("You are a sub-agent"));
}

// ------------------------------------------------------------------ the host

#[test]
fn a_missing_host_refuses_rather_than_granting_more() {
    // `NoSubagentHost` is what runs when the binary installed nothing. Falling
    // back to an unrestricted child would be worse than failing.
    let host = NoSubagentHost;
    let parent = parent_session(vec![]);
    let request = SubagentRequest::parse(&json!({"task": "t"})).unwrap();
    let error = host.resolve(&request, &parent).unwrap_err();
    assert!(format!("{error:#}").contains("delegation is not available"));
}

#[test]
fn the_tool_spec_is_the_one_the_parser_reads() {
    let spec = tool_spec().expect("subagent is a registered tool");
    assert_eq!(spec.name, "subagent");
    let required = spec.parameters["required"].as_array().unwrap();
    assert_eq!(required.len(), 1);
    assert_eq!(required[0], "task");
    // The description has to say the two things that make the call work: a
    // self-contained task, and that the child cannot delegate.
    assert!(spec.description.contains("self-contained"));
    assert!(spec.description.contains("cannot delegate further"));
}

// ----------------------------------------------------------- the observer

#[derive(Default)]
struct Recorded {
    attributions: Vec<String>,
    assistant: String,
    thinking: String,
    tool_calls: Vec<String>,
    tool_results: Vec<String>,
}

/// A cloneable handle onto a [`Recorded`].
///
/// `DelegationObserver` holds a `&mut dyn ChatObserver` for as long as it is
/// alive, so a test that asserts *between* deltas cannot also hold the borrow.
/// Going through `Arc<Mutex<_>>` lets the handle be cloned into the observer
/// while the test keeps one to read, and lets one observer span several blocks
/// (which is the case the once-per-block flag actually has to survive).
#[derive(Default, Clone)]
struct Labelled {
    inner: Arc<Mutex<Recorded>>,
}

impl Labelled {
    fn attributions(&self) -> Vec<String> {
        self.inner.lock().unwrap().attributions.clone()
    }

    fn assistant(&self) -> String {
        self.inner.lock().unwrap().assistant.clone()
    }

    fn thinking(&self) -> String {
        self.inner.lock().unwrap().thinking.clone()
    }

    fn tool_calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().tool_calls.clone()
    }

    fn tool_results(&self) -> Vec<String> {
        self.inner.lock().unwrap().tool_results.clone()
    }
}

impl ChatObserver for Labelled {
    fn attribution(&mut self, who: &str) {
        self.inner
            .lock()
            .unwrap()
            .attributions
            .push(who.to_string());
    }

    fn assistant_delta(&mut self, text: &str) {
        self.inner.lock().unwrap().assistant.push_str(text);
    }

    fn thinking_delta(&mut self, text: &str) {
        self.inner.lock().unwrap().thinking.push_str(text);
    }

    fn tool_call(&mut self, name: &str, _arguments: &str) {
        self.inner
            .lock()
            .unwrap()
            .tool_calls
            .push(name.to_string());
    }

    fn tool_result(&mut self, name: &str, _text: &str, _is_error: bool) {
        self.inner
            .lock()
            .unwrap()
            .tool_results
            .push(name.to_string());
    }
}

#[test]
fn a_streamed_block_is_labelled_once_not_per_delta() {
    // The label must appear exactly once across a multi-delta block, and the
    // streamed text itself must pass through intact and unmodified.
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(&mut sink, "explorer".to_string());

    observer.assistant_delta("Hel");
    observer.assistant_delta("lo");
    observer.assistant_delta(" world");
    observer.assistant_end();

    observer.thinking_delta("plan");
    observer.thinking_delta("ning");
    observer.thinking_end();

    assert_eq!(
        recorded.attributions(),
        vec!["[subagent:explorer]", "[subagent:explorer]"],
        "one attribution per block, not one per delta"
    );
    assert_eq!(recorded.assistant(), "Hello world");
    assert_eq!(recorded.thinking(), "planning");

    // A second block re-announces (flags reset at *_end), which is the only
    // reason this can be asserted at all: the borrow above spans both blocks.
    observer.assistant_delta("again");
    observer.assistant_end();
    assert_eq!(
        recorded.attributions(),
        vec![
            "[subagent:explorer]",
            "[subagent:explorer]",
            "[subagent:explorer]",
        ],
        "a new block re-announces"
    );
}

#[test]
fn tool_call_and_result_stay_labelled() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(&mut sink, "explorer".to_string());

    observer.tool_call("read_file", "{\"path\":\"x\"}");
    observer.tool_result("read_file", "ok", false);
    observer.tool_call("bash", "cargo test");
    observer.tool_result("bash", "fail", true);

    assert_eq!(
        recorded.tool_calls(),
        vec!["subagent:explorer:read_file", "subagent:explorer:bash"]
    );
    assert_eq!(
        recorded.tool_results(),
        vec!["subagent:explorer:read_file", "subagent:explorer:bash"]
    );
}

#[test]
fn a_persona_less_child_is_labelled_plain_subagent() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(&mut sink, String::new());

    observer.assistant_delta("hi");
    observer.assistant_end();

    assert_eq!(recorded.attributions(), vec!["[subagent]"]);
    assert_eq!(recorded.assistant(), "hi");
}
