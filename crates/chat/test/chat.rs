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
    use crate::turn::action_for_tool;
    use permissions::Action;
    use serde_json::json;

    // Read-only tools resolve to the file/directory they touch.
    let path = json!({"path": "src/main.rs"});
    assert_eq!(
        action_for_tool("read_file", &path),
        Action::read_file("src/main.rs")
    );
    assert_eq!(
        action_for_tool("read_lines", &path),
        Action::read_file("src/main.rs")
    );
    assert_eq!(
        action_for_tool("write_file", &path),
        Action::write_file("src/main.rs")
    );
    assert_eq!(
        action_for_tool("str_replace", &path),
        Action::write_file("src/main.rs")
    );

    // Path-based search/list tools fall back to the working directory.
    assert_eq!(
        action_for_tool("list_dir", &json!({})),
        Action::read_file(".")
    );
    assert_eq!(
        action_for_tool("grep", &json!({"pattern": "x"})),
        Action::read_file(".")
    );
    assert_eq!(
        action_for_tool("grep", &json!({"pattern": "x", "path": "src"})),
        Action::read_file("src")
    );
    assert_eq!(
        action_for_tool("find_files", &json!({"pattern": "**/*.rs", "base": "src"})),
        Action::read_file("src")
    );
    assert_eq!(
        action_for_tool("find_files", &json!({"pattern": "**/*.rs"})),
        Action::read_file(".")
    );

    // Command and network tools carry their target.
    assert_eq!(
        action_for_tool("bash", &json!({"command": "cargo test"})),
        Action::run_command("cargo test")
    );
    assert_eq!(
        action_for_tool("execute", &json!({"program": "rg", "args": ["x"]})),
        Action::run_command("rg")
    );
    assert_eq!(
        action_for_tool("web_fetch", &json!({"url": "https://example.com"})),
        Action::network("https://example.com")
    );
    assert_eq!(
        action_for_tool("web_search", &json!({"query": "rust"})),
        Action::network("rust")
    );

    // TODO tools use a synthetic in-memory target under read/write.
    assert_eq!(
        action_for_tool("todo_list", &json!({})),
        Action::read_file("todo:todos")
    );
    for (name, args) in [
        ("todo_add", json!({"title": "x"})),
        ("todo_toggle", json!({"id": "x", "completed": true})),
        ("todo_rename", json!({"id": "x", "title": "y"})),
        ("todo_remove", json!({"id": "x"})),
    ] {
        assert_eq!(
            action_for_tool(name, &args),
            Action::write_file("todo:todos")
        );
    }

    // A tool added later still goes through the policy.
    assert_eq!(
        action_for_tool("future_tool", &json!({})),
        Action::run_command("future_tool")
    );
}

#[test]
fn default_session_policy_permits_exploration_but_not_commands() {
    use crate::turn::action_for_tool;
    use permissions::{Policy, Verdict};
    use serde_json::json;

    let policy = Policy::new().with_rules(permissions::default_session_rules());

    // Regression: the previous default allowed only `src/**`, so the model could
    // not even list the repository it was asked about (denied `read .`).
    for (name, args) in [
        ("list_dir", json!({})),
        ("grep", json!({"pattern": "permission"})),
        ("find_files", json!({"pattern": "**/*.rs"})),
        ("read_file", json!({"path": "crates/permissions/src/lib.rs"})),
        ("read_file", json!({"path": "src/main.rs"})),
    ] {
        let action = action_for_tool(name, &args);
        assert_eq!(
            policy.allows(&action).unwrap(),
            Verdict::Allowed,
            "{name} should be allowed on a fresh session"
        );
    }

    // The default is still read-only.
    for (name, args) in [
        ("bash", json!({"command": "ls"})),
        ("execute", json!({"program": "ls", "args": []})),
        ("write_file", json!({"path": "src/main.rs", "content": "x"})),
        ("web_fetch", json!({"url": "https://example.com"})),
    ] {
        let action = action_for_tool(name, &args);
        assert_eq!(
            policy.allows(&action).unwrap(),
            Verdict::Denied,
            "{name} should be denied on a fresh session"
        );
    }

    // TODO mutations are allowed; their target is not a real file.
    assert_eq!(
        policy
            .allows(&action_for_tool("todo_add", &json!({"title": "x"})))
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
    let history = initial_history(&session, &PromptParts { launch_dir: "/work/project", memory: "" });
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
    assert_eq!(json["max_output_tokens"], 131072);
    // Nothing else is sent: the endpoint rejects unknown control fields.
    assert_eq!(json.as_object().unwrap().len(), 3);
}
