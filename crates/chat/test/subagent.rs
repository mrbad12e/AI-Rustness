//! Unit tests for the `subagent` feature.
//!
//! Everything here is offline: the parts worth pinning are the decisions (which
//! tools a child gets, which rules bound it, how the depth counter behaves, what
//! the parent reads back), not the HTTP request itself.

use super::*;
use crate::subagent::{
    compose_subagent_prompt, deeper, render_run_notes, tool_spec, DelegationObserver, NoteDigest,
};
use crate::{SubagentEvent, SubagentInfo};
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
    assert_eq!(parsed.scope, SubagentScope::All);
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

#[test]
fn the_scope_is_parsed_and_a_typo_is_a_correctable_error() {
    let web = SubagentRequest::parse(&json!({"task": "t", "scope": "web"})).unwrap();
    assert_eq!(web.scope, SubagentScope::Web);
    let repo = SubagentRequest::parse(&json!({"task": "t", "scope": "repo"})).unwrap();
    assert_eq!(repo.scope, SubagentScope::Repo);
    // Omitted means `all`, the historical behaviour.
    let omitted = SubagentRequest::parse(&json!({"task": "t"})).unwrap();
    assert_eq!(omitted.scope, SubagentScope::All);

    let error = SubagentRequest::parse(&json!({"task": "t", "scope": "workspace"})).unwrap_err();
    assert!(
        format!("{error:#}").contains("'scope' must be one of all, repo, web"),
        "{error:#}"
    );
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

#[test]
fn a_lane_narrows_a_child_without_losing_the_notes_bus() {
    // A web researcher should not be handed the repository, but it must still be
    // able to read and write the notes that make a delegation a shared effort.
    let available: Vec<String> = tools::tools().iter().map(|spec| spec.name.to_string()).collect();
    let refs: Vec<&str> = available.iter().map(String::as_str).collect();
    let web = tools::subagent_tools_scoped(&refs, SubagentScope::Web);
    assert!(web.contains(&"web_fetch"));
    assert!(!web.contains(&"read_file"));
    assert!(!web.contains(&"bash"));
    assert!(web.contains(&"note_search"));
    assert!(web.contains(&"note_add"));
    assert!(web.contains(&"todo_add"));

    let repo = tools::subagent_tools_scoped(&refs, SubagentScope::Repo);
    assert!(repo.contains(&"read_file"));
    assert!(!repo.contains(&"web_fetch"));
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

/// A digest entry, built the way `run_subagent` builds it.
fn digest(subject: &str, first_line: &str) -> NoteDigest {
    NoteDigest {
        subject: subject.to_string(),
        first_line: first_line.to_string(),
    }
}

#[test]
fn run_notes_digest_empty_when_no_notes() {
    // The block must render to nothing, so callers can append it unconditionally
    // without leaving a blank section in a prompt or a report.
    assert_eq!(render_run_notes(&[], 0), "");
}

#[test]
fn run_notes_digest_truncates_long_subject_and_body() {
    let long_subject = "s".repeat(120);
    let long_line = "b".repeat(300);
    let text = render_run_notes(&[digest(&long_subject, &long_line)], 1);

    // Caps are 40 and 90 chars *including* the ellipsis that replaces the cut.
    let line = text.lines().nth(1).expect("one bullet");
    let (subject, first_line) = line
        .trim()
        .trim_start_matches('•')
        .split_once(" — ")
        .expect("subject and line are separated");
    assert_eq!(subject.trim().chars().count(), 40, "subject cap: {line:?}");
    assert_eq!(first_line.chars().count(), 90, "line cap: {line:?}");
    assert!(subject.trim().ends_with('…'), "a cut must be visible: {line:?}");
    assert!(first_line.ends_with('…'), "a cut must be visible: {line:?}");
}

#[test]
fn run_notes_digest_caps_at_eight() {
    // The whole point is to cost less than the `note_search` it replaces, so the
    // count is capped even when the store returns more.
    let notes: Vec<NoteDigest> = (0..20)
        .map(|i| digest(&format!("subject {i}"), &format!("line {i}")))
        .collect();
    let text = render_run_notes(&notes, notes.len());
    // Counted separately from the total line count: a cap change should fail this
    // assertion, not arrive as a confusing mismatch with the notice below.
    let bullets = text
        .lines()
        .filter(|line| line.trim_start().starts_with('•'))
        .count();
    assert_eq!(bullets, 8, "at most 8 bullets: {text}");
}

#[test]
fn run_notes_digest_admits_when_more_exist() {
    // The digest used to clip silently, so a child could not know to call
    // `note_search`. It now says so, and as a lower bound: the caller only asks
    // the store for a probe of 9, so the true count may be higher.
    let eight: Vec<NoteDigest> = (0..8)
        .map(|i| digest(&format!("subject {i}"), &format!("line {i}")))
        .collect();

    let clipped = render_run_notes(&eight, 9);
    assert!(
        clipped.contains("at least 1 more note in this run"),
        "one note past the cap is singular: {clipped}"
    );

    let clipped = render_run_notes(&eight, 10);
    assert!(
        clipped.contains("at least 2 more notes in this run"),
        "two notes past the cap are plural: {clipped}"
    );

    // Exactly at the cap there is nothing to admit, so the line must not appear.
    let whole = render_run_notes(&eight, 8);
    assert!(
        !whole.contains("more note"),
        "a complete digest must not claim it was cut: {whole}"
    );
}

#[test]
fn to_tool_text_appends_run_notes_digest() {
    let report = SubagentReport {
        session_id: "s".to_string(),
        agent: "explorer".to_string(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: "Found the parser.".to_string(),
        steps: 2,
        cancelled: false,
        stopped: None,
        run_notes: vec![digest("src/parse.rs", "the tokenizer is hand-written")],
        run_note_total: 1,
    };
    let text = report.to_tool_text();
    // The answer is what the leader reads first; the digest follows it so the
    // findings cannot be mistaken for the report.
    assert!(
        text.trim_end().ends_with("the tokenizer is hand-written"),
        "{text}"
    );
    let answer = text.find("Found the parser.").expect("answer");
    let digest_at = text.find("Already established this run:").expect("digest");
    assert!(answer < digest_at, "the digest follows the answer: {text}");
}

#[test]
fn compose_subagent_prompt_includes_established_notes_block() {
    let parent = parent_session(vec![]);
    let target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        agent: "explorer".to_string(),
        system_prompt: "You explore code.".to_string(),
        skills: String::new(),
        permissions: vec![],
    };
    let request = SubagentRequest::parse(&json!({"task": "find the parser"})).unwrap();
    let notes = vec![digest("src/parse.rs", "the tokenizer is hand-written")];

    let with_notes = compose_subagent_prompt(&parent, &target, &["grep"], &request, &notes, notes.len());
    assert!(
        with_notes.contains("Already established this run:"),
        "a child must be told what the run already knows: {with_notes}"
    );
    assert!(with_notes.contains("src/parse.rs"));

    // Nothing recorded: the section is absent rather than empty, so a first
    // child's prompt is not padded with a header for an empty list.
    let without = compose_subagent_prompt(&parent, &target, &["grep"], &request, &[], 0);
    assert!(!without.contains("Already established this run:"));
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
        skills: String::new(),
        permissions: vec![],
    };
    let request = SubagentRequest::parse(&json!({"task": "find the parser"})).unwrap();
    let prompt = compose_subagent_prompt(&parent, &target, &["read_file", "grep"], &request, &[], 0);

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
    // The child is told which lane it is in and how to share findings.
    assert!(prompt.contains("Your lane:"), "{prompt}");
    assert!(prompt.contains("Knowledge handoff"), "{prompt}");
    assert!(prompt.contains("note_search"), "{prompt}");
    assert!(prompt.contains("scope:\"run\""), "{prompt}");
    assert!(prompt.contains("note_add"), "{prompt}");
    assert!(prompt.contains("todo_add"), "{prompt}");
    // A child's TODO list is its own; sharing it was the bug that merged an
    // explorer's checklist into the leader's plan.
    assert!(prompt.contains("belongs to this sub-session"), "{prompt}");
    assert!(!prompt.contains("list is shared with the leader"), "{prompt}");
    // A denial must be presented as final. A child that reads "permission
    // denied" as a transient error re-asks, and each re-ask is a paid request:
    // one delegation spent four requests in three seconds that way and the
    // burst tripped the provider's rate limit, killing the run.
    assert!(prompt.contains("Tool refusals are final"), "{prompt}");
    assert!(prompt.contains("do not call it again"), "{prompt}");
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
        skills: String::new(),
        permissions: vec![],
    };
    let request = SubagentRequest::parse(&json!({"task": "t"})).unwrap();
    let prompt = compose_subagent_prompt(&parent, &target, &["read_file"], &request, &[], 0);
    // Without an agent there is still an identity, not an empty system prompt.
    assert!(prompt.starts_with("You are a sub-agent"));
}

#[test]
fn the_child_prompt_names_installed_skills_when_the_host_supplies_them() {
    // A skill lives outside the launch directory, so a read grant alone is not
    // enough: the child must be told where the file is. The host (the binary)
    // supplies the line; this crate only places it.
    let parent = parent_session(vec![]);
    let mut target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        agent: "explorer".to_string(),
        system_prompt: "You explore code.".to_string(),
        skills: String::new(),
        permissions: vec![],
    };
    let request = SubagentRequest::parse(&json!({"task": "t"})).unwrap();

    // Nothing installed / not supplied: absent rather than an empty section.
    let plain = compose_subagent_prompt(&parent, &target, &["read_file"], &request, &[], 0);
    assert!(!plain.contains("Installed skills"), "{plain}");

    target.skills = "Installed skills live in `/home/x/.agents/skills` as `<name>/SKILL.md`."
        .to_string();
    let with_skills = compose_subagent_prompt(&parent, &target, &["read_file"], &request, &[], 0);
    assert!(with_skills.contains("/home/x/.agents/skills"), "{with_skills}");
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
    // The lane is a closed set so a typo is a correctable error, not a silent
    // widening to `all`.
    let scope = spec.parameters["properties"]["scope"]["enum"]
        .as_array()
        .expect("scope must be an enum");
    for lane in ["all", "repo", "web"] {
        assert!(scope.iter().any(|value| value == lane), "missing {lane}");
    }
    assert!(spec.description.contains("scope"));
}

// ----------------------------------------------------------- the observer

#[derive(Default)]
struct Recorded {
    attributions: Vec<String>,
    /// How many attributed blocks were closed (the trait method takes no text).
    attribution_ends: usize,
    /// Child-scoped starts.
    started: Vec<SubagentInfo>,
    /// Child-scoped structured events.
    events: Vec<SubagentEvent>,
    /// Child-scoped finishes, with the step count and stop reason the trait
    /// reports alongside the child's identity.
    finished: Vec<(SubagentInfo, usize, Option<String>)>,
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

    fn attribution_ends(&self) -> usize {
        self.inner.lock().unwrap().attribution_ends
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

    fn started(&self) -> Vec<SubagentInfo> {
        self.inner.lock().unwrap().started.clone()
    }

    fn events(&self) -> Vec<SubagentEvent> {
        self.inner.lock().unwrap().events.clone()
    }

    fn finished(&self) -> Vec<(SubagentInfo, usize, Option<String>)> {
        self.inner.lock().unwrap().finished.clone()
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

    fn attribution_end(&mut self) {
        self.inner.lock().unwrap().attribution_ends += 1;
    }

    fn subagent_started(&mut self, child: &SubagentInfo) {
        self.inner.lock().unwrap().started.push(child.clone());
    }

    fn subagent_event(&mut self, event: &SubagentEvent) {
        self.inner.lock().unwrap().events.push(event.clone());
    }

    fn subagent_finished(&mut self, child: &SubagentInfo, steps: usize, stopped: Option<&str>) {
        self.inner.lock().unwrap().finished.push((
            child.clone(),
            steps,
            stopped.map(str::to_string),
        ));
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
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
        },
    );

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
    // The labelled text path still happens; assistant_end emits one Message
    // because text was accumulated.
    assert_eq!(recorded.events().len(), 1);
    assert_eq!(recorded.started().len(), 0);
    assert_eq!(recorded.finished().len(), 0);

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
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "run tools".to_string(),
        },
    );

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
    // One ToolCall event per tool call, in addition to the labelled text.
    let events = recorded.events();
    let tool_calls: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::ToolCall { .. }))
        .collect();
    assert_eq!(tool_calls.len(), 2);
    // A multi-line argument produces a detail with no newline.
    observer.tool_call(
        "bash",
        "cargo build\n&& cargo test\n",
    );
    let events = recorded.events();
    let last = events.last().unwrap();
    assert!(
        matches!(last, SubagentEvent::ToolCall { detail, .. } if !detail.contains('\n')),
        "detail must not contain a newline: {last:?}"
    );
    assert!(
        matches!(last, SubagentEvent::ToolCall { tool, .. } if tool == "bash"),
        "expected bash tool call: {last:?}"
    );
}

#[test]
fn a_tool_call_detail_is_one_bounded_line() {
    // A `write_file` body or a long `bash` script must not reach the UI intact:
    // the pane draws a single row, and an unbounded detail would either be
    // clipped arbitrarily at draw time or pinned in the App.
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "run tools".to_string(),
        },
    );

    let arguments = format!(r#"{{"path":"src/main.rs","old_str":"{}"}}"#, "x".repeat(4_000));
    observer.tool_call("str_replace", &arguments);

    let events = recorded.events();
    let detail = match events.last() {
        Some(SubagentEvent::ToolCall { detail, .. }) => detail,
        other => panic!("expected a tool call event, got {other:?}"),
    };
    // Path tools report the path, not the whole argument blob.
    assert_eq!(detail, "src/main.rs");

    // And a tool with no recognised field is clipped, not passed through.
    let long = format!(r#"{{"pattern":"{}"}}"#, "y".repeat(4_000));
    observer.tool_call("grep", &long);
    let events = recorded.events();
    let detail = match events.last() {
        Some(SubagentEvent::ToolCall { detail, .. }) => detail,
        other => panic!("expected a tool call event, got {other:?}"),
    };
    assert!(
        detail.chars().count() <= 121,
        "detail must be bounded, got {} chars",
        detail.chars().count()
    );
    assert!(!detail.contains('\n'), "detail must be one line: {detail:?}");
}

#[test]
fn error_and_warning_produce_warning_events() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.error("boom");
    observer.warning("careful");

    let events = recorded.events();
    let warnings: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::Warning { .. }))
        .collect();
    assert_eq!(warnings.len(), 2);
}

#[test]
fn at_most_one_message_per_assistant_end() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_delta("part one");
    observer.assistant_delta("part two");
    observer.assistant_end();

    let events = recorded.events();
    let messages: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::Message { .. }))
        .collect();
    assert_eq!(messages.len(), 1);
    assert!(
        matches!(messages[0], SubagentEvent::Message { text } if text == "part onepart two"),
        "expected concatenated message: {messages:?}"
    );

    observer.assistant_delta("again");
    observer.assistant_end();
    let events = recorded.events();
    let messages: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::Message { .. }))
        .collect();
    assert_eq!(messages.len(), 2);
}

#[test]
fn a_persona_less_child_is_labelled_plain_subagent() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: String::new(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_delta("hi");
    observer.assistant_end();

    assert_eq!(recorded.attributions(), vec!["[subagent]"]);
    assert_eq!(recorded.attribution_ends(), 1);
    assert_eq!(recorded.assistant(), "hi");
}

#[test]
fn attribution_end_fires_once_per_announced_block() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_delta("Hel");
    observer.assistant_delta("lo");
    observer.assistant_end();

    observer.thinking_delta("plan");
    observer.thinking_delta("ning");
    observer.thinking_end();

    observer.assistant_delta("again");
    observer.assistant_end();

    assert_eq!(recorded.attribution_ends(), 3, "one end per announced block");
}

#[test]
fn attribution_end_not_emitted_for_non_streamed_block() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    // A non-streamed assistant() call never announced, so no end.
    observer.assistant("plain answer");
    observer.assistant_end();

    assert!(recorded.attributions().is_empty());
    assert_eq!(recorded.attribution_ends(), 0);
}

#[test]
fn attribution_end_not_emitted_for_end_without_delta() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_end();

    assert!(recorded.attributions().is_empty());
    assert_eq!(recorded.attribution_ends(), 0);
}
