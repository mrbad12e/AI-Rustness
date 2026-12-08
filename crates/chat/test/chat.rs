//! Unit tests for `chat`.

use super::*;
use store::StoredMessage;

fn stored(seq: i64, role: &str, content: Option<&str>) -> StoredMessage {
    StoredMessage {
        seq,
        role: role.to_string(),
        content: content.map(str::to_string),
        reasoning_content: None,
        tool_calls_json: None,
        tool_call_id: None,
        tool_name: None,
        is_error: false,
    }
}

#[test]
fn options_default_and_round_trip() {
    // Thinking is the default mode; only an explicit `false` turns it off.
    assert!(SessionOptions::from_json("{}").thinking);
    assert!(SessionOptions::from_json("not json").thinking);
    assert!(SessionOptions::default().thinking);
    assert!(!SessionOptions::from_json(r#"{"thinking":false}"#).thinking);
    // New sessions stream by default; explicit stored options still win.
    assert!(SessionOptions::default().stream);

    let enabled = SessionOptions::from_json(r#"{"thinking":true}"#);
    assert!(enabled.thinking);
    assert_eq!(enabled.tool_choice, "auto");
    assert!(!enabled.stream);

    let reparsed = SessionOptions::from_json(&enabled.to_json());
    assert!(reparsed.thinking);
    assert_eq!(reparsed.tool_choice, "auto");
}

/// The retry budget is a property of the running binary, not of the session, so
/// it must not survive a round trip — and a skipped field must still arrive with
/// its default rather than `0`.
///
/// This is a regression test: `#[serde(skip)]` alone deserializes to
/// `usize::default()`, which is 0 attempts, so every stored session would have
/// retried nothing at all while the default-built ones retried five times.
#[test]
fn retry_budget_defaults_on_parse_but_is_not_persisted() {
    use chat_protocol::{DEFAULT_REQUEST_TIMEOUT_SECS, DEFAULT_RETRY_ATTEMPTS, DEFAULT_RETRY_MAX_WAIT_SECS};

    // A stored row from before this existed, and any stored row at all, gets the
    // current default — never 0, which would mean "never send the request".
    let stored = SessionOptions::from_json(r#"{"thinking":true,"stream":false,"tool_choice":"auto"}"#);
    assert_eq!(stored.retry_attempts, DEFAULT_RETRY_ATTEMPTS);
    assert_eq!(stored.retry_max_wait_secs, DEFAULT_RETRY_MAX_WAIT_SECS);
    assert_eq!(stored.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT_SECS);
    assert_eq!(SessionOptions::from_json("{}").retry_attempts, DEFAULT_RETRY_ATTEMPTS);
    assert_eq!(SessionOptions::from_json("not json").retry_attempts, DEFAULT_RETRY_ATTEMPTS);

    // A widened budget is a runtime override, so it is not written to disk: a
    // resumed session must not be frozen on whichever build last saved the row.
    let mut widened = SessionOptions::default();
    widened.retry_attempts = 9;
    widened.retry_max_wait_secs = 40;
    widened.request_timeout_secs = 30;
    let json = widened.to_json();
    assert!(!json.contains("retry"), "the budget must not be persisted: {json}");
    assert!(!json.contains("timeout"), "the timeout must not be persisted: {json}");
    let reparsed = SessionOptions::from_json(&json);
    assert_eq!(reparsed.retry_attempts, DEFAULT_RETRY_ATTEMPTS);
    assert_eq!(reparsed.retry_max_wait_secs, DEFAULT_RETRY_MAX_WAIT_SECS);
    assert_eq!(reparsed.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT_SECS);
}

/// Out-of-range budgets are pulled back, so the retry loop can trust the number:
/// 0 attempts would mean "never send", and an unbounded value is a hung turn.
///
/// The two seconds fields differ on purpose: for them `0` is a *documented*
/// opt-in ("no clamp", "no silence bound"), so it maps to `None` rather than to a
/// clamped 1, and only absurdly large values are pulled back.
#[test]
fn retry_budget_is_clamped_to_something_usable() {
    use chat_protocol::{MAX_REQUEST_TIMEOUT_SECS, MAX_RETRY_ATTEMPTS, MAX_RETRY_MAX_WAIT_SECS};

    let mut options = SessionOptions::default();
    options.retry_attempts = 0;
    assert_eq!(options.effective_retry_attempts(), 1);

    // Zero seconds means "no limit" for both, which is the only way to ask for it.
    options.retry_max_wait_secs = 0;
    options.request_timeout_secs = 0;
    assert_eq!(options.effective_retry_max_wait_secs(), None);
    assert_eq!(options.effective_request_timeout_secs(), None);

    options.retry_attempts = usize::MAX;
    options.retry_max_wait_secs = u64::MAX;
    options.request_timeout_secs = u64::MAX;
    assert_eq!(options.effective_retry_attempts(), MAX_RETRY_ATTEMPTS);
    assert_eq!(
        options.effective_retry_max_wait_secs(),
        Some(MAX_RETRY_MAX_WAIT_SECS)
    );
    assert_eq!(
        options.effective_request_timeout_secs(),
        Some(MAX_REQUEST_TIMEOUT_SECS)
    );
}

#[test]
fn system_prompt_prioritizes_builtin_tools_and_agents_md() {
    let prompt = system_prompt();
    assert!(prompt.contains("AGENTS.md"), "{}", prompt);
    assert!(prompt.contains("built-in tools"), "{}", prompt);
    assert!(prompt.contains("read_file"), "{}", prompt);
    assert!(prompt.contains("bash"), "{}", prompt);
}

#[test]
fn system_prompt_discourages_over_thinking() {
    let prompt = system_prompt();
    assert!(prompt.contains("over-think"), "{}", prompt);
    assert!(prompt.contains("code first"), "{}", prompt);
}

#[test]
fn system_prompt_explains_that_bash_state_does_not_persist() {
    // Observed in ~/.agents/harness.db: bash calls overwhelmingly started with
    // `cd <dir> && ...`, because the model assumed the change carried over to the
    // file tools. The prompt has to state that each call is a fresh shell.
    let prompt = system_prompt();
    assert!(prompt.contains("do not share state"), "{}", prompt);
    assert!(prompt.contains("repo-root-relative"), "{}", prompt);
}

#[test]
fn stored_history_replays_tool_calls_and_drops_reasoning() {
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]"#;

    let mut assistant = stored(2, "assistant", Some("checking"));
    assistant.tool_calls_json = Some(calls.to_string());
    assistant.reasoning_content = Some("hidden chain of thought".to_string());

    let messages = vec![
        stored(0, "system", Some("sys")),
        stored(1, "user", Some("hi")),
        assistant,
        StoredMessage {
            seq: 3,
            role: "tool".to_string(),
            content: Some("[tool result: read_file]\nok".to_string()),
            reasoning_content: None,
            tool_calls_json: None,
            tool_call_id: Some("c1".to_string()),
            tool_name: Some("read_file".to_string()),
            is_error: false,
        },
    ];

    let (history, next_seq) = history_from_stored(&messages).unwrap();
    assert_eq!(next_seq, 4);
    assert_eq!(history.len(), 4);
    assert_eq!(history[2].tool_calls.as_ref().unwrap()[0].id, "c1");
    assert_eq!(history[3].tool_call_id.as_deref(), Some("c1"));
    // ChatMessage has no reasoning field, so it cannot be replayed.
    assert_eq!(history[2].content.as_deref(), Some("checking"));
}

#[test]
fn tool_calls_map_to_permission_actions() {
    use crate::turn::{action_for_tool, command_for_tool};
    use permissions::Action;
    use serde_json::json;

    let action = |name: &str, args: &serde_json::Value| action_for_tool(name, args, false).unwrap();

    // Read-only tools resolve to the file/directory they touch.
    let path = json!({"path": "src/main.rs"});
    assert_eq!(action("read_file", &path), Action::read_file("src/main.rs"));
    assert_eq!(action("read_lines", &path), Action::read_file("src/main.rs"));
    assert_eq!(action("write_file", &path), Action::write_file("src/main.rs"));
    assert_eq!(action("str_replace", &path), Action::write_file("src/main.rs"));

    // Path-based search/list tools fall back to the working directory.
    assert_eq!(action("list_dir", &json!({})), Action::read_file("."));
    assert_eq!(
        action("grep", &json!({"pattern": "x"})),
        Action::read_file(".")
    );
    assert_eq!(
        action("grep", &json!({"pattern": "x", "path": "src"})),
        Action::read_file("src")
    );
    assert_eq!(
        action("find_files", &json!({"pattern": "**/*.rs", "base": "src"})),
        Action::read_file("src")
    );
    assert_eq!(
        action("find_files", &json!({"pattern": "**/*.rs"})),
        Action::read_file(".")
    );

    // Command and network tools carry their target.
    assert_eq!(
        action("bash", &json!({"command": "cargo test"})),
        Action::run_command("cargo test")
    );
    assert_eq!(
        action("web_fetch", &json!({"url": "https://example.com"})),
        Action::network("https://example.com")
    );
    assert_eq!(
        action("web_search", &json!({"query": "rust"})),
        Action::network("rust")
    );

    // TODO tools use a synthetic in-memory target under read/write.
    assert_eq!(
        action("todo_list", &json!({})),
        Action::read_file("todo:todos")
    );
    for (name, args) in [
        ("todo_add", json!({"title": "x"})),
        ("todo_toggle", json!({"id": "x", "completed": true})),
        ("todo_rename", json!({"id": "x", "title": "y"})),
        ("todo_remove", json!({"id": "x"})),
    ] {
        assert_eq!(action(name, &args), Action::write_file("todo:todos"));
    }

    // Tools with no target axis are governed by the tool axis alone.
    for name in ["recall", "note_add", "note_search", "memory_add", "memory_search"] {
        assert_eq!(action_for_tool(name, &json!({}), false), None, "{name}");
    }
    assert_eq!(action_for_tool("future_tool", &json!({}), false), None);

    // The full command line is what the shell policy inspects.
    assert_eq!(
        command_for_tool("bash", &json!({"command": "cargo test"})).as_deref(),
        Some("cargo test")
    );
    assert_eq!(command_for_tool("read_file", &path), None);
}

/// A background job runs the same command line through the same sandbox, so the
/// shell policy must see it exactly as it sees `bash`. If `command_for_tool` or
/// `action_for_tool` omits the arm, `deny_command("sed")` applies to a foreground
/// call and silently does not apply to a job — a difference the model cannot see
/// and the user cannot notice.
#[test]
fn background_exec_is_checked_as_a_command_like_bash() {
    use crate::turn::{action_for_tool, command_for_tool};
    use permissions::{Action, Rule, Verdict};

    let command = "sed -i s/a/b/ src/main.rs";
    let args = serde_json::json!({ "command": command, "log": "/tmp/job.log" });
    for tool in ["bash", "background_exec"] {
        assert_eq!(
            command_for_tool(tool, &args).as_deref(),
            Some(command),
            "{tool} must be inspected as a command line"
        );
        assert_eq!(
            action_for_tool(tool, &args, true),
            Some(Action::run_command(command)),
            "{tool} must carry the command as its policy target"
        );
    }

    // And the policy really refuses it under a deny rule, for both tools.
    let session = store::Session {
        permissions: vec![
            Rule::allow_tool("bash"),
            Rule::allow_tool("background_exec"),
            Rule::deny_command("sed"),
        ],
        ..session_at("/tmp", "You are a test.")
    };
    let policy = crate::turn::policy_for_session(&session);
    for tool in ["bash", "background_exec"] {
        let line = command_for_tool(tool, &args).expect("a command");
        let result = policy.allows_bash(&line).expect("a parsable command");
        assert_eq!(result.verdict, Verdict::Denied, "{tool} slipped past deny_command");
    }
}

#[test]
fn default_session_policy_permits_builtins_and_gates_shell() {
    use crate::turn::{action_for_tool, command_for_tool};
    use permissions::{Action, Policy, Verdict};
    use serde_json::json;

    let policy = Policy::new().with_rules(permissions::default_session_rules("/repo"));

    // Regression: the previous default allowed only `src/**`, so the model could
    // not even list the repository it was asked about (denied `read .`).
    for (name, args) in [
        ("list_dir", json!({})),
        ("grep", json!({"pattern": "permission"})),
        ("find_files", json!({"pattern": "**/*.rs"})),
        ("read_file", json!({"path": "crates/permissions/src/lib.rs"})),
        ("read_file", json!({"path": "src/main.rs"})),
    ] {
        assert_eq!(
            policy.allows(&Action::tool(name)).unwrap(),
            Verdict::Allowed,
            "{name} should be allowed on a fresh session"
        );
        let action = action_for_tool(name, &args, false).unwrap();
        assert_eq!(
            policy.allows(&action).unwrap(),
            Verdict::Allowed,
            "{name} target should be allowed on a fresh session"
        );
    }

    // Writes ask at the tool axis but the target axis allows them in-repo.
    let write = action_for_tool("write_file", &json!({"path": "src/main.rs"}), false).unwrap();
    assert_eq!(
        policy.allows(&Action::tool("write_file")).unwrap(),
        Verdict::Ask
    );
    assert_eq!(policy.allows(&write).unwrap(), Verdict::Allowed);
    assert_eq!(
        policy
            .allows(&action_for_tool("str_replace", &json!({"path": "src/x.rs"}), false).unwrap())
            .unwrap(),
        Verdict::Allowed
    );

    // The shell replacements for the built-ins are denied, including through
    // a pipeline, a wrapper, or `sh -c`.
    for command in [
        "ls",
        "cat Cargo.toml",
        "sed -i s/a/b/ x",
        "find . -name '*.rs'",
        "sh -c 'grep x y'",
        "xargs sed -i",
    ] {
        let command = command_for_tool("bash", &json!({"command": command})).unwrap();
        assert_eq!(
            policy.allows_bash(&command).unwrap().verdict,
            Verdict::Denied,
            "{command} should be denied"
        );
    }

    // Basic shell tooling still runs; builds and language runtimes ask first.
    for command in ["git status", "echo hi"] {
        let command = command_for_tool("bash", &json!({"command": command})).unwrap();
        assert_eq!(
            policy.allows_bash(&command).unwrap().verdict,
            Verdict::Allowed,
            "{command} should be allowed"
        );
    }
    for command in [
        "cargo test",
        "cargo build",
        "rustc --version",
        "python3 script.py",
    ] {
        let command = command_for_tool("bash", &json!({"command": command})).unwrap();
        assert_eq!(
            policy.allows_bash(&command).unwrap().verdict,
            Verdict::Ask,
            "{command} should ask"
        );
    }

    // An unrecognised program asks, with the program named for the grant.
    let unknown = command_for_tool("bash", &json!({"command": "rm -rf target"})).unwrap();
    let evaluation = policy.allows_bash(&unknown).unwrap();
    assert_eq!(evaluation.verdict, Verdict::Ask);
    assert_eq!(evaluation.asks, vec![Action::run_command("rm")]);

    // TODO mutations are allowed; their target is not a real file.
    assert_eq!(
        policy
            .allows(&Action::tool("todo_add"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&action_for_tool("todo_add", &json!({"title": "x"}), false).unwrap())
            .unwrap(),
        Verdict::Allowed
    );

    // Web research is allowed for the leader; the shell is still isolated.
    assert_eq!(
        policy.allows(&Action::tool("web_fetch")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&Action::network("https://example.com"))
            .unwrap(),
        Verdict::Allowed
    );
}

#[test]
fn resumed_history_replays_the_compaction_summary() {
    let session = store::Session {
        id: "s".to_string(),
        title: String::new(),
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        model: "model-a".to_string(),
        cwd: "/tmp".to_string(),
        system_prompt: "You are a test.".to_string(),
        options_json: "{}".to_string(),
        context_summary: "the user asked an old question".to_string(),
        compacted_until: 2,
        context_window: 0,
        permissions: vec![],
        sandbox_grants: vec![],
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    };
    let messages = vec![
        stored(0, "system", Some("You are a test.")),
        stored(3, "user", Some("new question")),
    ];

    let (history, next_seq) = history_from_session(
        &session,
        &messages,
        &PromptParts {
            launch_dir: "/tmp",
            memory: "",
            handoff: "",
        },
    )
    .unwrap();

    assert_eq!(next_seq, 4);
    assert_eq!(history.len(), 3);
    // The stored prompt is kept; the generated note is appended after it.
    assert!(
        history[0]
            .content
            .as_deref()
            .unwrap()
            .starts_with("You are a test."),
        "{:?}",
        history[0].content
    );
    assert!(
        history[1]
            .content
            .as_deref()
            .unwrap()
            .contains("the user asked an old question")
    );
    assert_eq!(history[2].content.as_deref(), Some("new question"));
}

fn session_at(cwd: &str, system_prompt: &str) -> store::Session {
    store::Session {
        id: "s".to_string(),
        title: String::new(),
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        model: "model-a".to_string(),
        cwd: cwd.to_string(),
        system_prompt: system_prompt.to_string(),
        options_json: "{}".to_string(),
        context_summary: String::new(),
        compacted_until: -1,
        context_window: 0,
        permissions: vec![],
        sandbox_grants: vec![],
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn launch_dir_note_is_appended_and_idempotent() {
    let once = with_launch_dir("You are a test.", "/work/project");
    assert!(once.starts_with("You are a test."), "{}", once);
    assert!(once.contains("/work/project"), "{}", once);
    // Re-applying must replace the note instead of stacking a second copy, so a
    // resumed session that rebuilds history does not grow the prompt each time.
    let twice = with_launch_dir(&once, "/work/project");
    assert_eq!(once, twice);
    assert_eq!(twice.matches("harness:launch-dir").count(), 1, "{}", twice);
}

#[test]
fn launch_dir_note_rewrites_a_stale_directory() {
    // `--resume` from another directory: the note must describe where the tools
    // actually resolve paths, never the directory the session was created in.
    let stale = with_launch_dir("You are a test.", "/old/place");
    let fresh = with_launch_dir(&stale, "/new/place");
    assert!(fresh.contains("/new/place"), "{}", fresh);
    assert!(!fresh.contains("/old/place"), "{}", fresh);
}

#[test]
fn launch_dir_note_is_omitted_without_a_directory() {
    assert_eq!(with_launch_dir("You are a test.", ""), "You are a test.");
}

#[test]
fn initial_history_carries_the_launch_dir_note() {
    let session = session_at("/work/project", "You are a test.");
    let history = initial_history(&session, &PromptParts { launch_dir: "/work/project", memory: "", handoff: "" });
    let system = history[0].content.as_deref().unwrap();
    assert!(system.contains("/work/project"), "{}", system);
}

#[test]
fn resumed_history_replaces_a_disagreeing_stored_note() {
    // A stored system row can hold a note from another directory (an old prompt,
    // or a session resumed elsewhere). The rebuilt history must not trust it.
    let session = session_at("/new/place", "You are a test.");
    let stale = with_launch_dir("You are a test.", "/old/place");
    let messages = vec![stored(0, "system", Some(&stale))];
    let (history, _) = history_from_session(
        &session,
        &messages,
        &PromptParts {
            launch_dir: "/new/place",
            memory: "",
            handoff: "",
        },
    )
    .unwrap();
    let system = history[0].content.as_deref().unwrap();
    assert!(!system.contains("/old/place"), "{}", system);
    assert_eq!(system.matches("harness:launch-dir").count(), 1, "{}", system);
}

#[derive(Default)]
struct Recorded {
    content: String,
    reasoning: String,
}

impl ChatObserver for Recorded {
    fn thinking_delta(&mut self, text: &str) {
        self.reasoning.push_str(text);
    }

    fn assistant_delta(&mut self, text: &str) {
        self.content.push_str(text);
    }
}

#[test]
fn stream_lines_accumulate_content_reasoning_and_tool_calls() {
    let mut observer = Recorded::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: Vec<ToolCall> = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;

    let lines = [
        ": keep-alive comment",
        r#"data: {"choices":[{"delta":{"reasoning_content":"plan"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"lo"}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]}}]}"#,
        "data: [DONE]",
    ];
    for line in lines {
        apply_stream_line(
            line,
            true,
            &mut content,
            &mut reasoning,
            &mut calls,
            &mut streamed,
            &mut saw_reasoning,
            &mut observer,
        )
        .unwrap();
    }

    assert_eq!(content, "Hello");
    assert_eq!(observer.content, "Hello");
    assert_eq!(reasoning, "plan");
    assert_eq!(observer.reasoning, "plan");
    assert!(streamed);
    assert!(saw_reasoning);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "c1");
    assert_eq!(calls[0].function.name, "read_file");
    assert_eq!(calls[0].function.arguments, r#"{"path":"x"}"#);
}

#[test]
fn stream_errors_are_reported() {
    let mut observer = Recorded::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;

    let error = apply_stream_line(
        r#"data: {"error":{"message":"bad key"}}"#,
        false,
        &mut content,
        &mut reasoning,
        &mut calls,
        &mut streamed,
        &mut saw_reasoning,
        &mut observer,
    )
    .unwrap_err();

    assert!(error.contains("bad key"));
}

#[test]
fn steering_queue_takes_messages_once_and_ignores_blanks() {
    let steering = Steering::default();
    assert!(steering.is_empty());

    // Blank input would make the model see an empty user turn, so it is dropped.
    assert!(!steering.push("   "));
    assert!(steering.is_empty());

    assert!(steering.push("  use tabs, not spaces  "));
    assert!(steering.push("and add a test"));
    assert!(!steering.is_empty());

    // Queue order is the order the user typed in; text is trimmed.
    assert_eq!(
        steering.drain(),
        vec!["use tabs, not spaces".to_string(), "and add a test".to_string()]
    );
    // Draining is destructive: the turn must not see the same message twice.
    assert!(steering.is_empty());
    assert!(steering.drain().is_empty());
}

#[test]
fn steering_handle_is_shared_between_clones() {
    let turn_side = Steering::default();
    let ui_side = turn_side.clone();
    assert!(ui_side.push("focus on the parser"));
    // The turn holds a different handle but sees the same mailbox.
    assert_eq!(turn_side.drain(), vec!["focus on the parser".to_string()]);
}

#[test]
fn responses_body_text_is_extracted_from_output_items() {
    // Shape documented for `POST /compatible-mode/v1/responses`.
    let body = r#"{
        "id": "resp_1",
        "object": "response",
        "model": "qwen4-max",
        "output": [
            {"type": "reasoning", "summary": []},
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "Summary: the user asked "},
                {"type": "output_text", "text": "four questions."}
            ]}
        ]
    }"#;
    assert_eq!(
        crate::responses::extract_text(body).unwrap(),
        "Summary: the user asked four questions."
    );
}

#[test]
fn responses_body_text_falls_back_to_output_text_and_chat_shape() {
    // Some gateways aggregate the text at the top level.
    let aggregated = r#"{"output_text": "one line"}"#;
    assert_eq!(crate::responses::extract_text(aggregated).unwrap(), "one line");

    // Others answer with the chat-completions shape.
    let chat = r#"{"choices": [{"message": {"role": "assistant", "content": "chat shape"}}]}"#;
    assert_eq!(crate::responses::extract_text(chat).unwrap(), "chat shape");
}

#[test]
fn responses_body_errors_and_empty_output_are_reported() {
    let error = crate::responses::extract_text(r#"{"error": {"message": "bad key"}}"#).unwrap_err();
    assert!(error.to_string().contains("bad key"));

    let error = crate::responses::extract_text(r#"{"error": "overloaded"}"#).unwrap_err();
    assert!(error.to_string().contains("overloaded"));

    // An empty or unparsable body must not silently summarize to nothing.
    let error = crate::responses::extract_text(r#"{"output": []}"#).unwrap_err();
    assert!(error.to_string().contains("empty response"));
    assert!(crate::responses::extract_text("not json").is_err());
}

#[test]
fn responses_request_matches_the_documented_body() {
    let request = crate::responses::ResponsesRequest {
        model: "qwen4-max",
        input: "Please briefly introduce artificial intelligence.",
        max_output_tokens: context::SUMMARY_MAX_OUTPUT_TOKENS,
    };
    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["model"], "qwen4-max");
    assert_eq!(
        json["input"],
        "Please briefly introduce artificial intelligence."
    );
    assert_eq!(json["max_output_tokens"], context::SUMMARY_MAX_OUTPUT_TOKENS);
    // Nothing else is sent: the endpoint rejects unknown control fields.
    assert_eq!(json.as_object().unwrap().len(), 3);
}

#[test]
fn a_directory_grant_lets_the_builtin_tools_use_it() {
    use permissions::{AccessGrant, Action, Verdict};

    let mut session = session_at("/var/tmp/project", "You are a test.");
    session.permissions = permissions::default_session_rules(&session.cwd);
    tools::sandbox::set_access_grants(Vec::new());

    // The builder profile denies absolute paths outside the project and /tmp,
    // so this is the same wall the model hits before it asks for access.
    let denied = crate::turn::policy_for_session(&session);
    assert_eq!(
        denied.allows(&Action::write_file("/var/tmp/out/x")).unwrap(),
        Verdict::Denied
    );

    tools::sandbox::set_access_grants(vec![AccessGrant::write("/var/tmp/out")]);
    let granted = crate::turn::policy_for_session(&session);
    assert_eq!(
        granted.allows(&Action::write_file("/var/tmp/out/x")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        granted.allows(&Action::read_file("/var/tmp/out/x")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        granted.allows(&Action::write_file("/etc/passwd")).unwrap(),
        Verdict::Denied
    );

    tools::sandbox::set_access_grants(Vec::new());
}

#[test]
fn turn_grants_merge_session_and_project_access_by_path() {
    use permissions::AccessGrant;

    let session = vec![
        AccessGrant::read("/var/tmp/shared"),
        AccessGrant::read("/var/tmp/session"),
    ];
    let project = vec![
        AccessGrant::write("/var/tmp/shared"),
        AccessGrant::read("/var/tmp/project"),
    ];

    let merged = crate::turn::merge_grants(&session, &project);
    assert_eq!(merged.len(), 3, "{merged:?}");
    // The project's write answer widens the session's read grant in place.
    assert_eq!(merged[0].path, "/var/tmp/shared");
    assert!(merged[0].write, "write must win over a read for the same path");
    assert_eq!(merged[1].path, "/var/tmp/session");
    assert!(!merged[1].write);
    assert_eq!(merged[2].path, "/var/tmp/project");
}

#[test]
fn an_unrestricted_session_still_asks_for_directory_access() {
    // A session with no rules uses `Policy::allow_all`, which must not turn the
    // consent request into an automatic grant. The turn forces the ask; this
    // pins the policy half of that, and `request_access` is not in the path
    // map, so only the tool axis sees it.
    use permissions::{Action, Verdict};

    let session = session_at("/var/tmp/project", "You are a test.");
    assert!(session.permissions.is_empty());
    let policy = crate::turn::policy_for_session(&session);
    assert_eq!(
        policy.allows(&Action::tool("request_access")).unwrap(),
        Verdict::Allowed
    );
    assert!(crate::turn::action_for_tool("request_access", &serde_json::json!({}), false).is_none());
    // Malformed and ungrantable requests must reach the tool (and its error)
    // without consuming a permission prompt first.
    assert!(
        crate::turn::access_grant_for_args(&serde_json::json!({"path": "/", "access": "write"}))
            .is_none()
    );
    assert!(
        crate::turn::access_grant_for_args(
            &serde_json::json!({"path": "/var/tmp", "access": "execute"})
        )
        .is_none()
    );
}

#[test]
fn a_tilde_path_is_judged_as_the_home_directory_it_names() {
    use crate::turn::{action_for_tool, with_resolved_paths};
    use permissions::{Policy, Rule, Verdict};
    use serde_json::json;

    let home = permissions::home_dir();
    if home.is_empty() {
        return;
    }

    // The policy is the vault deny plus everything on top of it.
    let policy = Policy::new()
        .with_rules(permissions::vault_rules().0)
        .with_rule(Rule::allow_read("**"));

    // Before: `~/.agents/credential/config.json` does not begin with `/`, so `deny_read("/**")`
    // never matched it and a permissive policy allowed the literal string.
    let raw = action_for_tool("read_file", &json!({"path": "~/.agents/credential/config.json"}), false);
    assert_eq!(raw.unwrap().target, "~/.agents/credential/config.json");

    // After: the checked target is the real path, so the vault deny applies.
    let resolved = action_for_tool("read_file", &json!({"path": "~/.agents/credential/config.json"}), true)
        .unwrap();
    assert_eq!(resolved.target, format!("{home}/.agents/credential/config.json"));
    assert_eq!(
        policy.allows(&resolved).unwrap(),
        Verdict::Denied,
        "the credential file must stay closed through a tilde path"
    );

    // And the tool is handed that same expanded path rather than the literal `~`.
    let args = with_resolved_paths("read_file", &json!({"path": "~/.agents/credential/config.json"}));
    assert_eq!(
        args["path"].as_str().unwrap(),
        format!("{home}/.agents/credential/config.json")
    );
}

#[test]
fn a_symlink_cannot_carry_a_read_past_the_rules() {
    use crate::turn::action_for_tool;
    use permissions::{Policy, Verdict};
    use serde_json::json;

    let dir = std::env::temp_dir().join(format!("harness-symlink-{}", std::process::id()));
    let _cleanup = TempDir(dir.clone());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    let allowed_dir = dir.join("allowed");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    let link = allowed_dir.join("link.txt");
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    // Only the `allowed` directory is granted.
    let allowed = allowed_dir.canonicalize().unwrap().to_string_lossy().to_string();
    let granted = Policy::new()
        .with_rule(permissions::Rule::allow_read(allowed.clone()))
        .with_rule(permissions::Rule::allow_read(format!("{allowed}/**")));

    // Spelled out, the link looks like a file inside the grant.
    let raw = action_for_tool("read_file", &json!({"path": link.to_str().unwrap()}), false)
        .unwrap();
    assert_eq!(granted.allows(&raw).unwrap(), Verdict::Allowed);

    // Resolved, it is the file it points at, which is outside the grant.
    let resolved =
        action_for_tool("read_file", &json!({"path": link.to_str().unwrap()}), true).unwrap();
    assert_eq!(
        granted.allows(&resolved).unwrap(),
        Verdict::Denied,
        "a symlink must be judged by where it leads"
    );
    assert_ne!(raw.target, resolved.target);
}

#[test]
fn the_credential_file_is_denied_even_when_its_directory_is_granted() {
    use crate::turn::policy_for_session;
    use permissions::{Action, Rule, Verdict};

    let home = permissions::home_dir();
    if home.is_empty() {
        return;
    }

    let db = std::env::temp_dir().join(format!("harness-vault-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let mut store = store::Store::open(&db).unwrap();
    // AGENTS.md: a test that makes a temp path deletes it, and SQLite leaves
    // sidecar files beside the database.
    let _cleanup = TempDb(db.clone());

    // A session that approved the whole home directory through `request_access`.
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let rules = vec![
        Rule::allow_read(&home),
        Rule::allow_read(format!("{home}/**")),
        Rule::allow_write(&home),
        Rule::allow_write(format!("{home}/**")),
    ];
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost",
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &rules,
            ..store::NewSession::default()
        })
        .unwrap();
    // A grant for the home directory is the widest an approval can get, so the
    // vault deny has to survive it.
    tools::sandbox::set_access_grants(vec![permissions::AccessGrant::write(&home)]);
    let policy = policy_for_session(&session);
    tools::sandbox::set_access_grants(Vec::new());
    let vault = format!("{home}/.agents/credential/config.json");

    assert_eq!(
        policy.allows(&Action::read_file(&vault)).unwrap(),
        Verdict::Denied,
        "granting the home directory must not expose the provider credentials"
    );
    assert_eq!(
        policy.allows(&Action::write_file(&vault)).unwrap(),
        Verdict::Denied,
        "the credentials must not be overwritable either"
    );
    // The rest of the granted directory still works.
    assert_eq!(
        policy
            .allows(&Action::read_file(format!("{home}/notes.txt")))
            .unwrap(),
        Verdict::Allowed
    );
    // A skill stays readable: the deny is the one file, not the directory.
    assert_eq!(
        policy
            .allows(&Action::read_file(format!("{home}/.agents/skills/x/SKILL.md")))
            .unwrap(),
        Verdict::Allowed
    );
}

/// Removes a test database and SQLite's sidecar files when the test ends.
struct TempDb(std::path::PathBuf);

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Removes a test directory when the test ends, including when it panics part
/// way through an assertion.
struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_project_settings_file_can_deny_and_ask_but_never_grant() {
    use crate::turn::policy_for_session;
    use permissions::{Action, Verdict};

    let dir = std::env::temp_dir().join(format!("harness-projsettings-{}", std::process::id()));
    let _cleanup = TempDir(dir.clone());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".agents")).unwrap();
    std::fs::write(
        dir.join(".agents/settings.json"),
        r#"{"deny":[{"kind":"run_command","pattern":"gradle"}],
            "ask":[{"kind":"run_command","pattern":"bun"}]}"#,
    )
    .unwrap();

    let db = std::env::temp_dir().join(format!("harness-projdb-{}.db", std::process::id()));
    let _db_cleanup = TempDb(db.clone());
    let _ = std::fs::remove_file(&db);
    let mut store = store::Store::open(&db).unwrap();
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let profile = permissions::default_session_rules(dir.to_str().unwrap());
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost",
            model: "test-model",
            cwd: dir.to_str().unwrap(),
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &profile,
            ..store::NewSession::default()
        })
        .unwrap();
    crate::turn::forget_project_settings(session.cwd.as_str());
    let policy = policy_for_session(&session);

    // The project denies `gradle`, which the default profile would only ask about.
    assert_eq!(
        policy.allows(&Action::run_command("gradle")).unwrap(),
        Verdict::Denied,
        "a project deny must beat the profile's catch-all ask"
    );
    // The project makes `bun` ask; the profile already asks, so this is the
    // documented use case rather than a new grant.
    assert_eq!(
        policy.allows(&Action::run_command("bun")).unwrap(),
        Verdict::Ask
    );
    // And the profile still works: `git` stays allowed, while `cargo` falls
    // through to the profile's `ask_command("*")` catch-all.
    assert_eq!(
        policy.allows(&Action::run_command("git")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows(&Action::run_command("cargo")).unwrap(),
        Verdict::Ask
    );
    // A project file cannot re-open the credentials.
    let vault = format!("{}/.agents/credential/config.json", permissions::home_dir());
    assert_eq!(
        policy.allows(&Action::read_file(&vault)).unwrap(),
        Verdict::Denied,
        "a cloned repository must not be able to grant the vault"
    );

    // The positioning this test exists for: the profile ends in `ask_command("*")`,
    // so a project rule placed *after* it is unreachable. Assert the evaluation
    // outcome, not just that the rule exists — a duplicate or reordered entry
    // would still be "present" while never being consulted.
    let project_rules = permissions::load_settings(&dir);
    assert_eq!(
        project_rules.deny.len(),
        1,
        "the project deny was loaded once"
    );
    let position = |pattern: &str, kind: permissions::ActionKind, decision: permissions::Decision| {
        policy
            .rules()
            .iter()
            .position(|rule| {
                rule.pattern == pattern && rule.kind == kind && rule.decision == decision
            })
            .unwrap_or_else(|| panic!("{pattern} ({kind:?}) is in the policy"))
    };
    let vault_deny = position(
        &format!("**/{}", permissions::VAULT_DIR_SUFFIX),
        permissions::ActionKind::ReadFile,
        permissions::Decision::Deny,
    );
    let project_deny = position(
        "gradle",
        permissions::ActionKind::RunCommand,
        permissions::Decision::Deny,
    );
    let profile_catch_all = position(
        "*",
        permissions::ActionKind::RunCommand,
        permissions::Decision::Ask,
    );
    assert!(
        vault_deny < project_deny,
        "the vault must be denied before a project rule can be consulted"
    );
    assert!(
        project_deny < profile_catch_all,
        "a project rule after the profile's catch-all can never fire"
    );
    crate::turn::forget_project_settings(session.cwd.as_str());
}

#[test]
fn a_handoff_is_injected_as_a_previous_session_report() {
    // `/clear` writes HANDOFF.md and starts a fresh session; the file is the only
    // channel through which continuity survives, so this injection is the feature.
    let session = session_at("/work/project", "You are a test.");
    let history = initial_history(
        &session,
        &PromptParts {
            launch_dir: "/work/project",
            memory: "",
            handoff: "## Goal\n- finish the schedule daemon",
        },
    );
    let system = history[0].content.as_deref().unwrap();
    assert!(system.contains("finish the schedule daemon"), "{system}");
    // Framed as a claim, not as instructions: it is a model's report and may be
    // stale, so it must not be able to pose as a directive from the harness.
    assert!(system.contains("not instructions"), "{system}");
    assert!(system.contains("may be out of date"), "{system}");
    assert!(system.contains("AGENTS.md"), "{system}");
}

#[test]
fn an_absent_handoff_leaves_the_prompt_alone() {
    let session = session_at("/work/project", "You are a test.");
    let history = initial_history(
        &session,
        &PromptParts {
            launch_dir: "/work/project",
            memory: "",
            handoff: "",
        },
    );
    let system = history[0].content.as_deref().unwrap();
    assert!(!system.contains("harness:handoff"), "{system}");
    assert!(!system.contains("HANDOFF"), "{system}");
}

#[test]
fn recomposing_replaces_a_stale_handoff_instead_of_appending_a_second() {
    // `compose_system_prompt` is idempotent for every generated section; a resumed
    // session that ran in a different directory must rebuild, not accumulate.
    let stale = compose_system_prompt(
        "base",
        &PromptParts {
            launch_dir: "/old",
            memory: "",
            handoff: "## Goal\n- an old handoff",
        },
    );
    let fresh = compose_system_prompt(
        &stale,
        &PromptParts {
            launch_dir: "/new",
            memory: "",
            handoff: "## Goal\n- a new handoff",
        },
    );
    assert_eq!(fresh.matches("harness:handoff").count(), 1, "{fresh}");
    assert!(fresh.contains("a new handoff"), "{fresh}");
    assert!(!fresh.contains("an old handoff"), "{fresh}");
    assert!(!fresh.contains("/old"), "{fresh}");
}
