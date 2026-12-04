//! Unit tests for the `subagent` feature.
//!
//! Everything here is offline: the parts worth pinning are the decisions (which
//! tools a child gets, which rules bound it, how the depth counter behaves, what
//! the parent reads back), not the HTTP request itself.

use super::*;
use crate::subagent::{compose_subagent_prompt, deeper, tool_spec};
use permissions::Rule;
use serde_json::json;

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

// ------------------------------------------------------------ the tool budget

#[test]
fn the_step_budget_refuses_calls_past_the_limit() {
    let mut budget = StepAcceptance::new(2);
    assert!(!budget.is_exhausted());
    assert!(budget.accept().is_ok());
    assert!(budget.accept().is_ok());
    let refused = budget.accept().unwrap_err();
    assert!(refused.contains("2-tool-call budget"), "{refused}");
    assert!(budget.is_exhausted());
    assert_eq!(budget.steps(), 2);
    // The refusal is sticky: the run is over budget, it does not recover.
    assert!(budget.accept().is_err());
    assert!(budget.is_exhausted());
}

#[test]
fn a_zero_budget_refuses_the_first_call() {
    let mut budget = StepAcceptance::new(0);
    assert!(budget.accept().is_err());
    assert!(budget.is_exhausted());
    assert_eq!(budget.steps(), 0);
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
        step_limit: MAX_SUBAGENT_STEPS,
        stopped: None,
    };
    let text = report.to_tool_text();
    assert!(text.contains("sub-agent 'explorer'"));
    assert!(text.contains("4/24 tool call(s)"));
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
        step_limit: MAX_SUBAGENT_STEPS,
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
        steps: MAX_SUBAGENT_STEPS,
        step_limit: MAX_SUBAGENT_STEPS,
        stopped: Some("ran out of budget".to_string()),
    };
    let text = report.to_tool_text();
    let caveat = text.find("[stopped: ran out of budget]").expect("caveat");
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